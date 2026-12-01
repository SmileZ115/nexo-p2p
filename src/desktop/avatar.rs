use std::{
    fs::File,
    io::{Cursor, Read},
    path::PathBuf,
    time::{Duration, Instant},
};

use crate::profile::{
    ASSET_BYTES, AVATAR_BYTES, AvatarFrame, FULL_AVATAR_BYTES, PROFILE_IMAGE_BYTES,
};
use anyhow::{Context, Result, ensure};
use eframe::egui;
use image::{
    AnimationDecoder, Frame, ImageDecoder, ImageFormat, RgbaImage, codecs::gif,
    imageops::FilterType,
};

const MAX_BYTES: u64 = 12 * 1024 * 1024;
const MAX_FRAMES: usize = 48;

#[derive(Clone, Copy)]
pub(super) enum ImageKind {
    Avatar,
    Banner,
}

impl ImageKind {
    fn title(self) -> &'static str {
        match self {
            Self::Avatar => "Escolher foto de perfil",
            Self::Banner => "Escolher banner de perfil",
        }
    }

    fn dimensions(self) -> (u32, u32) {
        match self {
            Self::Avatar => (768, 768),
            Self::Banner => (960, 320),
        }
    }
    fn limit(self) -> usize {
        match self {
            Self::Avatar => FULL_AVATAR_BYTES,
            Self::Banner => ASSET_BYTES,
        }
    }
}

pub(super) async fn choose(kind: ImageKind) -> Result<Option<Vec<u8>>> {
    let Some(path) = choose_file(kind.title(), true).await? else {
        return Ok(None);
    };
    tokio::task::spawn_blocking(move || {
        let mut data = Vec::new();
        File::open(&path)
            .with_context(|| format!("Não foi possível abrir o arquivo {}", path.display()))?
            .take(MAX_BYTES + 1)
            .read_to_end(&mut data)
            .with_context(|| format!("Falha ao ler {}", path.display()))?;
        process_image_bytes(kind, data).map(Some)
    })
    .await?
}

fn process_image_bytes(kind: ImageKind, data: Vec<u8>) -> Result<Vec<u8>> {
    ensure!(
        data.len() as u64 <= MAX_BYTES,
        "Escolha uma imagem de até 12 MB."
    );
    let (width, height) = kind.dimensions();
    let format = image::guess_format(&data)
        .context("Formato de imagem não suportado (use PNG, JPG, GIF ou WebP).")?;
    let limits = limits(8192, 128 * 1024 * 1024);
    if format == ImageFormat::Gif {
        let mut decoder = gif::GifDecoder::new(Cursor::new(data))
            .context("Falha ao abrir o GIF animado.")?;
        decoder.set_limits(limits)?;
        let frames = decoder
            .into_frames()
            .take(MAX_FRAMES)
            .map(|frame| {
                let frame = frame?;
                let resized = match kind {
                    ImageKind::Avatar => {
                        let side = frame.buffer().width().min(frame.buffer().height()).min(320);
                        crop(frame.buffer(), side, side)
                    }
                    ImageKind::Banner => crop(frame.buffer(), 768, 256),
                };
                Ok(Frame::from_parts(resized, 0, 0, frame.delay()))
            })
            .collect::<image::ImageResult<Vec<_>>>()
            .context("Falha ao decodificar os quadros do GIF.")?;
        return encode_gif(&frames, kind.limit());
    }
    let mut reader = image::ImageReader::with_format(Cursor::new(data), format);
    reader.limits(limits);
    let photo = reader
        .decode()
        .context("Não foi possível abrir a imagem de perfil.")?
        .into_rgba8();
    let cropped = match kind {
        ImageKind::Avatar => {
            let side = photo.width().min(photo.height()).min(width);
            crop(&photo, side, side)
        }
        ImageKind::Banner => crop(&photo, width, height),
    };
    if cropped.pixels().all(|pixel| pixel.0[3] == 255) {
        bounded_jpeg(cropped, kind.limit())
    } else {
        bounded_png(cropped, kind.limit())
    }
}

fn limits(side: u32, bytes: u64) -> image::Limits {
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(side);
    limits.max_image_height = Some(side);
    limits.max_alloc = Some(bytes);
    limits
}

fn crop(image: &RgbaImage, width: u32, height: u32) -> RgbaImage {
    image::DynamicImage::ImageRgba8(image.clone())
        .resize_to_fill(width, height, FilterType::Lanczos3)
        .into_rgba8()
}

fn bounded_jpeg(mut image: RgbaImage, limit: usize) -> Result<Vec<u8>> {
    loop {
        let rgb = image::DynamicImage::ImageRgba8(image.clone()).into_rgb8();
        for quality in [94, 88, 81, 72, 62] {
            let mut bytes = Vec::new();
            image::codecs::jpeg::JpegEncoder::new_with_quality(&mut bytes, quality)
                .encode_image(&rgb)?;
            if bytes.len() <= limit {
                return Ok(bytes);
            }
        }
        let (w, h) = image.dimensions();
        ensure!(w > 8 && h > 8, "Imagem de perfil grande demais.");
        image = image::imageops::resize(&image, w * 3 / 4, h * 3 / 4, FilterType::Triangle);
    }
}

fn bounded_png(mut image: RgbaImage, limit: usize) -> Result<Vec<u8>> {
    loop {
        let mut encoded = Cursor::new(Vec::new());
        image.write_to(&mut encoded, ImageFormat::Png)?;
        let bytes = encoded.into_inner();
        if bytes.len() <= limit {
            return Ok(bytes);
        }
        let (width, height) = image.dimensions();
        ensure!(
            width > 4 && height > 4,
            "A imagem de perfil é grande demais."
        );
        image =
            image::imageops::resize(&image, width * 3 / 4, height * 3 / 4, FilterType::Triangle);
    }
}

fn encode_gif(frames: &[Frame], limit: usize) -> Result<Vec<u8>> {
    let first = frames.first().context("O GIF não contém quadros.")?;
    let (mut width, mut height) = first.buffer().dimensions();
    loop {
        let mut bytes = Vec::new();
        {
            let mut encoder = gif::GifEncoder::new_with_speed(&mut bytes, 15);
            encoder.set_repeat(gif::Repeat::Infinite)?;
            for frame in frames {
                let raster =
                    image::imageops::resize(frame.buffer(), width, height, FilterType::Triangle);
                encoder.encode_frame(Frame::from_parts(raster, 0, 0, frame.delay()))?;
            }
        }
        if bytes.len() <= limit {
            return Ok(bytes);
        }
        ensure!(
            width > 8 && height > 8,
            "O GIF ultrapassa o limite do perfil."
        );
        width = width * 3 / 4;
        height = height * 3 / 4;
    }
}

pub(super) fn room_images(
    avatar: Option<&[u8]>,
    banner: Option<&[u8]>,
) -> crate::profile::ProfileImages {
    let banner_limit = PROFILE_IMAGE_BYTES
        .saturating_sub(avatar.map_or(0, <[u8]>::len))
        .min(ASSET_BYTES);
    let mut compact = None;
    let banner = banner.and_then(|data| {
        if data.len() <= banner_limit {
            return Some(data);
        }
        compact = (|| {
            let animated = matches!(image::guess_format(data), Ok(ImageFormat::Gif));
            let mut frames = decode(data, if animated { MAX_FRAMES } else { 1 }).ok()?;
            if animated {
                return encode_gif(&frames, banner_limit).ok();
            }
            let image = frames.pop()?.into_buffer();
            if image.pixels().all(|pixel| pixel.0[3] == 255) {
                bounded_jpeg(image, banner_limit).ok()
            } else {
                bounded_png(image, banner_limit).ok()
            }
        })();
        None
    });
    crate::profile::ProfileImages::new(avatar, banner.or(compact.as_deref()))
}

pub(super) fn thumbnail(data: &[u8]) -> Option<Vec<u8>> {
    let photo = decode(data, 1).ok()?.into_iter().next()?.into_buffer();
    bounded_png(image::imageops::thumbnail(&photo, 32, 32), AVATAR_BYTES).ok()
}

fn decode(data: &[u8], count: usize) -> Result<Vec<Frame>> {
    ensure!(
        data.len() <= FULL_AVATAR_BYTES.max(ASSET_BYTES),
        "Imagem de perfil grande demais."
    );
    let format = image::guess_format(data)?;
    let limits = limits(2048, 32 * 1024 * 1024);
    if format == ImageFormat::Gif {
        let mut decoder = gif::GifDecoder::new(Cursor::new(data))?;
        decoder.set_limits(limits)?;
        let (w, h) = decoder.dimensions();
        let count = count.min((6_000_000_u32 / w.saturating_mul(h).max(1)).max(1) as usize);
        return Ok(decoder
            .into_frames()
            .take(count)
            .collect::<image::ImageResult<_>>()?);
    }
    let mut reader = image::ImageReader::with_format(Cursor::new(data), format);
    reader.limits(limits);
    Ok(vec![Frame::new(reader.decode()?.into_rgba8())])
}

pub(super) fn controls(
    ui: &mut egui::Ui,
    image: &mut Option<Vec<u8>>,
    busy: bool,
    kind: ImageKind,
) -> bool {
    ui.horizontal(|ui| {
        let noun = match kind {
            ImageKind::Avatar => "foto",
            ImageKind::Banner => "banner",
        };
        let choose = ui
            .add_enabled(
                !busy,
                egui::Button::new(if image.is_some() {
                    format!("Trocar {noun}")
                } else {
                    kind.title().to_owned()
                }),
            )
            .clicked();
        if busy {
            ui.spinner();
        } else if image.is_some() && ui.small_button(format!("Remover {noun}")).clicked() {
            *image = None;
        }
        choose
    })
    .inner
}

#[derive(Default)]
pub(super) struct ImageCache {
    key: Option<egui::Id>,
    frames: Vec<(Duration, egui::ColorImage)>,
    start: Option<Instant>,
    texture: Option<egui::TextureHandle>,
    shown: usize,
}

impl ImageCache {
    pub fn current_size(&self) -> Option<[usize; 2]> {
        Some(self.frames.get(self.shown)?.1.size)
    }

    pub fn texture(&mut self, ui: &egui::Ui, data: Option<&[u8]>) -> Option<egui::TextureId> {
        self.texture_at(ui, data, false)
    }

    fn texture_at(
        &mut self,
        ui: &egui::Ui,
        data: Option<&[u8]>,
        small: bool,
    ) -> Option<egui::TextureId> {
        let key = data.map(|bytes| egui::Id::new((bytes, small)));
        if self.key != key {
            *self = Self {
                key,
                ..Default::default()
            };
            let frames = decode(data?, MAX_FRAMES).ok()?;
            self.start = Some(Instant::now());
            self.frames = frames
                .into_iter()
                .map(|frame| {
                    let (numerator, denominator) = frame.delay().numer_denom_ms();
                    let duration = Duration::from_millis(u64::from(
                        (numerator / denominator.max(1)).clamp(25, 10_000),
                    ));
                    let rgba = frame.into_buffer();
                    let rgba = if small && rgba.width().max(rgba.height()) > 72 {
                        image::imageops::thumbnail(&rgba, 72, 72)
                    } else {
                        rgba
                    };
                    let image = egui::ColorImage::from_rgba_unmultiplied(
                        [rgba.width() as usize, rgba.height() as usize],
                        rgba.as_raw(),
                    );
                    (duration, image)
                })
                .collect();
        }
        if self.frames.is_empty() {
            return None;
        }
        let mut index = 0;
        if self.frames.len() > 1 {
            let total = self
                .frames
                .iter()
                .map(|(delay, _)| delay.as_millis())
                .sum::<u128>();
            let mut position = self.start?.elapsed().as_millis() % total;
            for (i, (duration, _)) in self.frames.iter().enumerate() {
                if position < duration.as_millis() {
                    index = i;
                    ui.ctx().request_repaint_after(Duration::from_millis(
                        (duration.as_millis() - position) as u64,
                    ));
                    break;
                }
                position -= duration.as_millis();
            }
        }
        if let Some(texture) = &mut self.texture {
            if self.shown != index {
                texture.set(self.frames[index].1.clone(), egui::TextureOptions::LINEAR);
            }
        } else {
            self.texture = Some(ui.ctx().load_texture(
                "imagem de perfil",
                self.frames[index].1.clone(),
                egui::TextureOptions::LINEAR,
            ));
        }
        self.shown = index;
        self.texture.as_ref().map(egui::TextureHandle::id)
    }
}

pub(super) fn show(
    ui: &mut egui::Ui,
    photo: Option<&[u8]>,
    cache: &mut ImageCache,
    size: f32,
    frame: AvatarFrame,
    sense: egui::Sense,
) -> egui::Response {
    let (rect, response) = ui.allocate_exact_size(egui::Vec2::splat(size), sense);
    let (image, mask) = match frame {
        AvatarFrame::Fire => (
            super::identity_art::fire_aperture(rect),
            AvatarFrame::Square,
        ),
        AvatarFrame::Default => (rect, frame),
        _ => (rect.shrink(3.0), frame),
    };
    let outline = super::profile_decor::face_outline(image, mask);
    if let Some(texture) = cache.texture_at(ui, photo, size <= 38.0) {
        let mut mesh = egui::Mesh::with_texture(texture);
        let mut vertex = |pos: egui::Pos2| {
            let uv = (pos - image.min) / image.size();
            mesh.vertices.push(egui::epaint::Vertex {
                pos,
                uv: egui::pos2(uv.x, uv.y),
                color: egui::Color32::WHITE,
            });
        };
        vertex(image.center());
        for &pos in &outline {
            vertex(pos);
        }
        for i in 1..=outline.len() as u32 {
            mesh.add_triangle(0, i, if i == outline.len() as u32 { 1 } else { i + 1 });
        }
        ui.painter().add(egui::Shape::mesh(mesh));
    } else {
        let center = image.center();
        let radius = image.width() * 0.5;
        let gray = egui::Color32::from_rgb(165, 167, 183);
        let mut mesh = egui::Mesh::default();
        let surface = egui::Color32::from_rgb(83, 86, 104);
        mesh.colored_vertex(center, surface);
        for &pos in &outline {
            mesh.colored_vertex(pos, surface);
        }
        for i in 1..=outline.len() as u32 {
            mesh.add_triangle(0, i, if i == outline.len() as u32 { 1 } else { i + 1 });
        }
        ui.painter().add(egui::Shape::mesh(mesh));
        ui.painter()
            .circle_filled(center - egui::vec2(0.0, radius * 0.26), radius * 0.27, gray);
        let shoulders = egui::Rect::from_center_size(
            center + egui::vec2(0.0, radius * 0.34),
            egui::vec2(radius * 1.16, radius * 0.58),
        );
        ui.painter()
            .rect_filled(shoulders, (radius * 0.31).max(1.0), gray);
    }
    if frame == AvatarFrame::Fire {
        super::identity_art::fire_frame(ui, rect);
    } else {
        super::profile_ui::avatar_frame(ui, rect, frame);
    }
    response
}

#[cfg(target_os = "linux")]
pub(super) async fn choose_file(
    title: &'static str,
    _images_only: bool,
) -> Result<Option<PathBuf>> {
    let request = ashpd::desktop::file_chooser::SelectedFiles::open_file()
        .title(title)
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
pub(super) async fn choose_file(title: &'static str, images_only: bool) -> Result<Option<PathBuf>> {
    tokio::task::spawn_blocking(move || {
        use std::{ffi::OsString, mem::size_of, os::windows::ffi::OsStringExt};
        use windows_sys::Win32::UI::Controls::Dialogs::{
            CommDlgExtendedError, GetOpenFileNameW, OFN_FILEMUSTEXIST, OFN_NOCHANGEDIR,
            OFN_PATHMUSTEXIST, OPENFILENAMEW,
        };
        let mut path = vec![0_u16; 32_768];
        let filter: Vec<_> = if images_only {
            "Imagens\0*.gif;*.png;*.jpg;*.jpeg;*.webp\0Todos os arquivos\0*.*\0\0"
        } else {
            "Todos os arquivos\0*.*\0\0"
        }
        .encode_utf16()
        .collect();
        let title: Vec<_> = title.encode_utf16().chain([0]).collect();
        let mut options = OPENFILENAMEW {
            lStructSize: size_of::<OPENFILENAMEW>() as u32,
            lpstrFilter: filter.as_ptr(),
            lpstrTitle: title.as_ptr(),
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

#[cfg(target_os = "linux")]
pub(super) async fn choose_save_path(
    title: &'static str,
    file_name: String,
) -> Result<Option<PathBuf>> {
    let request = ashpd::desktop::file_chooser::SelectedFiles::open_file()
        .title(title)
        .modal(true)
        .directory(true)
        .multiple(false)
        .send()
        .await?;
    let files = match request.response() {
        Ok(files) => files,
        Err(ashpd::Error::Response(ashpd::desktop::ResponseError::Cancelled)) => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    Ok(files
        .uris()
        .first()
        .and_then(|url| url.to_file_path().ok())
        .map(|dir| dir.join(file_name)))
}

#[cfg(windows)]
pub(super) async fn choose_save_path(
    title: &'static str,
    file_name: String,
) -> Result<Option<PathBuf>> {
    tokio::task::spawn_blocking(move || {
        use std::{ffi::OsString, mem::size_of, os::windows::ffi::OsStringExt};
        use windows_sys::Win32::UI::Controls::Dialogs::{
            CommDlgExtendedError, GetSaveFileNameW, OFN_NOCHANGEDIR, OFN_OVERWRITEPROMPT,
            OFN_PATHMUSTEXIST, OPENFILENAMEW,
        };
        let mut path = vec![0_u16; 32_768];
        for (i, unit) in file_name.encode_utf16().take(path.len() - 1).enumerate() {
            path[i] = unit;
        }
        let filter: Vec<_> = "Todos os arquivos\0*.*\0\0".encode_utf16().collect();
        let title: Vec<_> = title.encode_utf16().chain([0]).collect();
        let mut options = OPENFILENAMEW {
            lStructSize: size_of::<OPENFILENAMEW>() as u32,
            lpstrFilter: filter.as_ptr(),
            lpstrTitle: title.as_ptr(),
            lpstrFile: path.as_mut_ptr(),
            nMaxFile: path.len() as u32,
            Flags: OFN_OVERWRITEPROMPT | OFN_PATHMUSTEXIST | OFN_NOCHANGEDIR,
            ..Default::default()
        };
        if unsafe { GetSaveFileNameW(&mut options) } == 0 {
            let code = unsafe { CommDlgExtendedError() };
            if code != 0 {
                anyhow::bail!("O seletor de destino do Windows falhou ({code}).");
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

#[test]
fn preserves_animation_and_builds_a_bounded_avatar_thumbnail() -> Result<()> {
    let frames = [
        Frame::from_parts(
            RgbaImage::from_pixel(96, 96, image::Rgba([255, 0, 0, 255])),
            0,
            0,
            image::Delay::from_numer_denom_ms(100, 1),
        ),
        Frame::from_parts(
            RgbaImage::from_pixel(96, 96, image::Rgba([0, 0, 255, 255])),
            0,
            0,
            image::Delay::from_numer_denom_ms(120, 1),
        ),
    ];
    let encoded = encode_gif(&frames, FULL_AVATAR_BYTES)?;
    let decoded = decode(&encoded, MAX_FRAMES)?;
    assert_eq!(decoded.len(), 2);
    assert_eq!(decoded[0].delay().numer_denom_ms(), (100, 1));
    assert_ne!(
        decoded[0].buffer().get_pixel(48, 48),
        decoded[1].buffer().get_pixel(48, 48)
    );
    let thumbnail = thumbnail(&encoded).context("Missing thumbnail.")?;
    assert!(thumbnail.len() <= AVATAR_BYTES);
    assert_eq!(image::guess_format(&thumbnail)?, ImageFormat::Png);
    Ok(())
}

#[test]
fn processes_png_webp_and_serializes_preferences() -> Result<()> {
    let img = RgbaImage::from_pixel(64, 64, image::Rgba([20, 140, 220, 255]));
    let mut png_bytes = Cursor::new(Vec::new());
    img.write_to(&mut png_bytes, ImageFormat::Png)?;
    let processed_avatar = process_image_bytes(ImageKind::Avatar, png_bytes.into_inner())?;
    assert!(!processed_avatar.is_empty() && processed_avatar.len() <= FULL_AVATAR_BYTES);

    let mut webp_bytes = Cursor::new(Vec::new());
    img.write_to(&mut webp_bytes, ImageFormat::WebP)?;
    let processed_banner = process_image_bytes(ImageKind::Banner, webp_bytes.into_inner())?;
    assert!(!processed_banner.is_empty() && processed_banner.len() <= ASSET_BYTES);

    let mut prefs = crate::preferences::Preferences::default();
    prefs.avatar = Some(processed_avatar.clone());
    prefs.banner = Some(processed_banner.clone());
    let json = serde_json::to_vec_pretty(&prefs)?;
    let decoded: crate::preferences::Preferences = serde_json::from_slice(&json)?;
    assert_eq!(decoded.avatar.as_deref(), Some(processed_avatar.as_slice()));
    assert_eq!(decoded.banner.as_deref(), Some(processed_banner.as_slice()));
    Ok(())
}

#[test]
fn decodes_and_thumbnails_avatar_between_asset_and_full_avatar_limit() -> Result<()> {
    // Regression test: ImageKind::Avatar encodes up to FULL_AVATAR_BYTES (100 KiB),
    // while ASSET_BYTES is 88 KiB. A ~95 KiB avatar must decode and thumbnail cleanly!
    let mut noisy = image::RgbImage::new(512, 512);
    let mut state = 0x1234_5678_9abc_def0_u64;
    for p in noisy.pixels_mut() {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        *p = image::Rgb([state as u8, (state >> 8) as u8, (state >> 16) as u8]);
    }
    let avatar_bytes = (1..=100)
        .find_map(|q| {
            let mut bytes = Vec::new();
            image::codecs::jpeg::JpegEncoder::new_with_quality(&mut bytes, q)
                .encode_image(&noisy)
                .ok()?;
            (bytes.len() > ASSET_BYTES && bytes.len() <= FULL_AVATAR_BYTES).then_some(bytes)
        })
        .context("Could not synthesize JPEG in (88 KiB..=100 KiB]")?;
    let frames = decode(&avatar_bytes, MAX_FRAMES)?;
    assert_eq!(frames.len(), 1);
    assert!(thumbnail(&avatar_bytes).is_some());
    Ok(())
}
