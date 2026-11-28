use std::{
    fs::File,
    io::{BufReader, Cursor, Read},
    path::PathBuf,
};

use anyhow::{Context, Result, ensure};
use eframe::egui;

const SIZE: u32 = 96;
const MAX_BYTES: u64 = 12 * 1024 * 1024;

pub(super) async fn choose() -> Result<Option<Vec<u8>>> {
    let Some(path) = choose_file().await? else {
        return Ok(None);
    };
    tokio::task::spawn_blocking(move || {
        let mut data = Vec::new();
        File::open(path)?
            .take(MAX_BYTES + 1)
            .read_to_end(&mut data)?;
        ensure!(
            data.len() as u64 <= MAX_BYTES,
            "Escolha um PNG de até 12 MB."
        );
        let mut reader = image::ImageReader::with_format(
            BufReader::new(Cursor::new(data)),
            image::ImageFormat::Png,
        );
        let mut limits = image::Limits::default();
        limits.max_image_width = Some(4096);
        limits.max_image_height = Some(4096);
        limits.max_alloc = Some(80 * 1024 * 1024);
        reader.limits(limits);
        let mut photo = reader
            .decode()
            .context("Não foi possível abrir o PNG de até 4096 × 4096.")?
            .resize_to_fill(SIZE, SIZE, image::imageops::FilterType::Triangle)
            .into_rgba8();
        let radius = SIZE as f32 / 2.0;
        for (x, y, pixel) in photo.enumerate_pixels_mut() {
            let distance = (x as f32 + 0.5 - radius).hypot(y as f32 + 0.5 - radius);
            pixel.0[3] = (f32::from(pixel.0[3]) * (radius - distance).clamp(0.0, 1.0)) as u8;
        }
        let mut encoded = Cursor::new(Vec::new());
        photo.write_to(&mut encoded, image::ImageFormat::Png)?;
        Ok(Some(encoded.into_inner()))
    })
    .await?
}

pub(super) fn controls(ui: &mut egui::Ui, photo: &mut Option<Vec<u8>>, busy: bool) -> bool {
    ui.horizontal(|ui| {
        let choose = ui
            .add_enabled(
                !busy,
                egui::Button::new(if photo.is_some() {
                    "Trocar foto"
                } else {
                    "Escolher foto (PNG)"
                }),
            )
            .clicked();
        if busy {
            ui.spinner();
        } else if photo.is_some() && ui.small_button("Remover foto").clicked() {
            *photo = None;
        }
        choose
    })
    .inner
}

pub(super) fn show(
    ui: &mut egui::Ui,
    nick: &str,
    photo: Option<&[u8]>,
    cache: &mut Option<(egui::Id, egui::TextureHandle)>,
) {
    if let Some(data) = photo {
        let id = egui::Id::new(data);
        if cache.as_ref().is_none_or(|(key, _)| *key != id)
            && let Ok(image) = image::load_from_memory_with_format(data, image::ImageFormat::Png)
        {
            let image = image.into_rgba8();
            let size = [image.width() as usize, image.height() as usize];
            let color = egui::ColorImage::from_rgba_unmultiplied(size, image.as_raw());
            *cache = Some((
                id,
                ui.ctx()
                    .load_texture("avatar", color, egui::TextureOptions::LINEAR),
            ));
        }
        if let Some((_, texture)) = cache.as_ref().filter(|(key, _)| *key == id) {
            ui.image((texture.id(), egui::Vec2::splat(30.0)));
            return;
        }
    } else {
        *cache = None;
    }
    let (rect, _) = ui.allocate_exact_size(egui::Vec2::splat(30.0), egui::Sense::hover());
    let colors = super::style::palette(ui.ctx());
    ui.painter()
        .circle_filled(rect.center(), 15.0, colors.surface);
    if let Some(initial) = nick.chars().next() {
        ui.painter().text(
            rect.center(),
            egui::Align2::CENTER_CENTER,
            initial.to_uppercase().to_string(),
            egui::FontId::proportional(15.0),
            colors.text,
        );
    }
}

#[cfg(target_os = "linux")]
pub(super) async fn choose_file() -> Result<Option<PathBuf>> {
    let request = ashpd::desktop::file_chooser::SelectedFiles::open_file()
        .title("Escolher foto de perfil")
        .modal(true)
        .multiple(false)
        .send()
        .await?;
    let files = match request.response() {
        Ok(files) => files,
        Err(ashpd::Error::Response(ashpd::desktop::ResponseError::Cancelled)) => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    Ok(files.uris().first().and_then(|url| url.to_file_path().ok()))
}

#[cfg(windows)]
pub(super) async fn choose_file() -> Result<Option<PathBuf>> {
    tokio::task::spawn_blocking(|| {
        use std::{ffi::OsString, mem::size_of, os::windows::ffi::OsStringExt};
        use windows_sys::Win32::UI::Controls::Dialogs::{
            CommDlgExtendedError, GetOpenFileNameW, OFN_FILEMUSTEXIST, OFN_NOCHANGEDIR,
            OFN_PATHMUSTEXIST, OPENFILENAMEW,
        };
        let mut path = vec![0_u16; 32_768];
        let filter: Vec<_> = "Imagem PNG\0*.png\0\0".encode_utf16().collect();
        let mut options = OPENFILENAMEW {
            lStructSize: size_of::<OPENFILENAMEW>() as u32,
            lpstrFilter: filter.as_ptr(),
            lpstrFile: path.as_mut_ptr(),
            nMaxFile: path.len() as u32,
            Flags: OFN_FILEMUSTEXIST | OFN_PATHMUSTEXIST | OFN_NOCHANGEDIR,
            ..Default::default()
        };
        if unsafe { GetOpenFileNameW(&mut options) } == 0 {
            let code = unsafe { CommDlgExtendedError() };
            if code != 0 {
                anyhow::bail!("O seletor de arquivos do Windows falhou ({code}).");
            }
            return Ok(None);
        }
        let len = path
            .iter()
            .position(|&value| value == 0)
            .unwrap_or(path.len());
        Ok(Some(PathBuf::from(OsString::from_wide(&path[..len]))))
    })
    .await?
}
