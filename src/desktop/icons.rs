use eframe::egui::{self, Color32, Rect};

#[derive(Clone, Copy)]
pub enum Icon {
    Broadcast,
    StopBroadcast,
    Settings,
    Shop,
    Chat,
    Coins,
    Participants,
    Back,
    Pip,
    Focus,
    Grid,
    Fullscreen,
    ExitFullscreen,
    Minimize,
    Restore,
    WindowMaximize,
    WindowRestore,
    Play,
    Send,
    Check,
    Audio,
    Muted,
    Leave,
    Close,
}
impl Icon {
    fn asset(self) -> (&'static str, &'static [u8]) {
        match self {
            Self::Broadcast => (
                "broadcast",
                include_bytes!("../../assets/icons/broadcast.svg"),
            ),
            Self::StopBroadcast => (
                "stop-broadcast",
                include_bytes!("../../assets/icons/stop-broadcast.svg"),
            ),
            Self::Chat => ("chat", include_bytes!("../../assets/icons/chat.svg")),
            Self::Shop => ("shop", include_bytes!("../../assets/icons/shop.svg")),
            Self::Coins => ("coins", include_bytes!("../../assets/icons/coins.svg")),
            Self::Settings => (
                "settings",
                include_bytes!("../../assets/icons/settings.svg"),
            ),
            Self::Participants => (
                "participants",
                include_bytes!("../../assets/icons/participants.svg"),
            ),
            Self::Back => ("back", include_bytes!("../../assets/icons/back.svg")),
            Self::Pip => ("pip", include_bytes!("../../assets/icons/pip.svg")),
            Self::Focus => ("focus", include_bytes!("../../assets/icons/focus.svg")),
            Self::Grid => ("grid", include_bytes!("../../assets/icons/grid.svg")),
            Self::Fullscreen => (
                "fullscreen",
                include_bytes!("../../assets/icons/fullscreen.svg"),
            ),
            Self::ExitFullscreen => (
                "exit-fullscreen",
                include_bytes!("../../assets/icons/exit-fullscreen.svg"),
            ),
            Self::Minimize => (
                "minimize",
                include_bytes!("../../assets/icons/minimize.svg"),
            ),
            Self::Restore => ("restore", include_bytes!("../../assets/icons/restore.svg")),
            Self::WindowMaximize => (
                "window-maximize",
                include_bytes!("../../assets/icons/window-maximize.svg"),
            ),
            Self::WindowRestore => (
                "window-restore",
                include_bytes!("../../assets/icons/window-restore.svg"),
            ),
            Self::Play => ("play", include_bytes!("../../assets/icons/play.svg")),
            Self::Send => ("copy", include_bytes!("../../assets/icons/copy.svg")),
            Self::Check => ("check", include_bytes!("../../assets/icons/check.svg")),
            Self::Audio => ("audio", include_bytes!("../../assets/icons/audio.svg")),
            Self::Muted => ("muted", include_bytes!("../../assets/icons/muted.svg")),
            Self::Leave => ("leave", include_bytes!("../../assets/icons/leave.svg")),
            Self::Close => ("close", include_bytes!("../../assets/icons/close.svg")),
        }
    }
}

pub fn paint(ui: &egui::Ui, rect: Rect, icon: Icon, color: Color32) {
    let (name, svg) = icon.asset();
    let key = egui::Id::new(("interface-svg", name));
    let ctx = ui.ctx();
    let cached = ctx.data(|data| data.get_temp::<egui::TextureHandle>(key));
    let texture = cached.or_else(|| {
        let tree = resvg::usvg::Tree::from_data(svg, &resvg::usvg::Options::default()).ok()?;
        let mut pixels = resvg::tiny_skia::Pixmap::new(72, 72)?;
        let scale = 72.0 / tree.size().width();
        resvg::render(
            &tree,
            resvg::tiny_skia::Transform::from_scale(scale, scale),
            &mut pixels.as_mut(),
        );
        let image = egui::ColorImage::from_rgba_premultiplied([72, 72], pixels.data());
        let texture = ctx.load_texture(name, image, egui::TextureOptions::LINEAR);
        ctx.data_mut(|data| data.insert_temp(key, texture.clone()));
        Some(texture)
    });
    if let Some(texture) = texture {
        ui.painter().image(
            texture.id(),
            rect,
            Rect::from_min_max(egui::Pos2::ZERO, egui::pos2(1.0, 1.0)),
            color,
        );
    }
}
