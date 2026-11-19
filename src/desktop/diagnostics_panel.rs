use eframe::egui::{self, Align, Layout, RichText};
use uuid::Uuid;

use crate::{Status, diagnostics::Diagnostics, metrics::Link};

use super::{ACCENT, card, peer_state, watch::Stream};

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Selection {
    #[default]
    Capture,
    Peer(Uuid),
    Stream(Uuid),
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Media {
    #[default]
    Video,
    Audio,
}

#[derive(Default)]
pub struct Panel {
    selected: Selection,
    media: Media,
}

impl Panel {
    pub fn show(
        &mut self,
        ui: &mut egui::Ui,
        status: &Status,
        streams: &[Stream],
        log: &Diagnostics,
    ) {
        let view = log.view();
        ui.horizontal(|ui| {
            ui.heading("Diagnóstico");
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui.button("Copiar log").clicked() {
                    ui.ctx().copy_text(log.export());
                }
                if let Some(path) = &view.path {
                    if ui.button("Copiar caminho").clicked() {
                        ui.ctx().copy_text(path.clone());
                    }
                }
            });
        });
        ui.add_space(10.0);

        let mut sources = vec![(Selection::Capture, "Minha transmissão".to_owned())];
        if let Some(broadcast) = &status.broadcast {
            for peer in &broadcast.peers {
                sources.push((
                    Selection::Peer(peer.id),
                    format!("Envio a {}", &peer.id.simple().to_string()[..8]),
                ));
            }
        }
        for stream in streams {
            sources.push((Selection::Stream(stream.id), stream.name.clone()));
        }
        if !sources.iter().any(|(id, _)| *id == self.selected) {
            self.selected = Selection::Capture;
        }
        ui.horizontal_wrapped(|ui| {
            egui::ComboBox::from_id_salt("diagnostics-source")
                .width(230.0)
                .selected_text(
                    sources
                        .iter()
                        .find(|(id, _)| *id == self.selected)
                        .map_or("", |(_, name)| name),
                )
                .show_ui(ui, |ui| {
                    for (id, name) in sources {
                        ui.selectable_value(&mut self.selected, id, name);
                    }
                });
            ui.selectable_value(&mut self.media, Media::Video, "Vídeo");
            ui.selectable_value(&mut self.media, Media::Audio, "Áudio");
        });
        ui.add_space(8.0);

        egui::ScrollArea::vertical().show(ui, |ui| {
            let cards = self.values(status, streams);
            let columns = ((ui.available_width() / 200.0) as usize).clamp(1, 3);
            for row in cards.chunks(columns) {
                ui.columns(columns, |cells| {
                    for ((label, value), ui) in row.iter().zip(cells) {
                        card().show(ui, |ui| {
                            ui.set_min_width(ui.available_width());
                            ui.weak(*label);
                            ui.label(RichText::new(value).size(18.0).strong().color(ACCENT));
                        });
                    }
                });
                ui.add_space(8.0);
            }
            ui.add_space(14.0);
            ui.label(RichText::new("Eventos da sessão").strong());
            if let Some(path) = &view.path {
                ui.weak(path);
            }
            card().show(ui, |ui| {
                ui.set_min_width(ui.available_width());
                egui::ScrollArea::vertical()
                    .id_salt("events")
                    .max_height(330.0)
                    .stick_to_bottom(true)
                    .show(ui, |ui| {
                        for line in view.recent {
                            ui.monospace(line);
                        }
                    });
            });
        });
    }

    fn values(&self, status: &Status, streams: &[Stream]) -> Vec<(&'static str, String)> {
        let mut values = Vec::new();
        match self.selected {
            Selection::Stream(id) => {
                if let Some(stream) = streams.iter().find(|stream| stream.id == id) {
                    values.push(("Conexão", stream.status().to_owned()));
                    if let Some(viewer) = stream.viewer() {
                        let network = *viewer.network.lock().unwrap();
                        if self.media == Media::Video {
                            let (width, height) = viewer.video_size();
                            let resolution = if width > 0 {
                                format!("{width} × {height}")
                            } else {
                                "—".into()
                            };
                            values.extend([
                                ("Resolução recebida", resolution),
                                ("Quadros decodificados", format!("{} fps", viewer.fps)),
                                (
                                    "Quadros substituídos na janela",
                                    viewer.skipped_frames.to_string(),
                                ),
                            ]);
                            link_values(&mut values, network.video);
                        } else {
                            values.push((
                                "Pico na saída",
                                viewer.audio_dbfs.map_or_else(
                                    || "Silêncio".into(),
                                    |db| format!("{db:.1} dBFS"),
                                ),
                            ));
                            values.push((
                                "Buffers recebidos na amostra",
                                viewer.audio_buffers.to_string(),
                            ));
                            link_values(&mut values, network.audio);
                        }
                    }
                }
            }
            Selection::Capture | Selection::Peer(_) => {
                if let Some(broadcast) = &status.broadcast {
                    if let Selection::Peer(id) = self.selected {
                        if let Some(peer) = broadcast.peers.iter().find(|peer| peer.id == id) {
                            values.push(("Conexão", peer_state(peer.state).to_owned()));
                            let link = if self.media == Media::Video {
                                peer.network.video
                            } else {
                                peer.network.audio
                            };
                            link_values(&mut values, link);
                        }
                    }
                    if self.media == Media::Video {
                        values.push(("Captura", broadcast.source.to_owned()));
                        values.push(("Codificador", broadcast.codec.to_owned()));
                        if let Some(sample) = broadcast.metrics {
                            values.extend([
                                ("Quadros capturados", format!("{} fps", sample.capture_fps)),
                                ("Quadros codificados", format!("{} fps", sample.encoded_fps)),
                                ("Taxa de vídeo", format!("{} kb/s", sample.video_kbps)),
                            ]);
                        }
                    } else {
                        values.push(("Fonte", broadcast.audio_source.to_owned()));
                        if let Some(sample) = broadcast.metrics {
                            values.push((
                                "Pico de áudio",
                                sample.audio_dbfs.map_or_else(
                                    || "Silêncio".into(),
                                    |db| format!("{db:.1} dBFS"),
                                ),
                            ));
                            values.push(("Buffers de áudio", sample.audio_buffers.to_string()));
                        }
                    }
                } else {
                    values.push((
                        "Captura",
                        if status.starting {
                            "Em preparação"
                        } else {
                            "Inativa"
                        }
                        .into(),
                    ));
                }
            }
        }
        values
    }
}

fn link_values(values: &mut Vec<(&'static str, String)>, link: Link) {
    let delay = |ms: Option<f64>| ms.map_or_else(|| "—".into(), |ms| format!("{ms:.0} ms"));
    values.extend([
        ("Ida e volta (RTT)", delay(link.rtt_ms)),
        ("Jitter", delay(link.jitter_ms)),
        (
            "Pacotes perdidos",
            link.lost_packets
                .map_or_else(|| "—".into(), |lost| lost.to_string()),
        ),
    ]);
}
