use std::path::PathBuf;

use anyhow::Result;
use eframe::egui::{self, RichText, Vec2};

use crate::report::{self, Submitted};

use super::{Desktop, Event, open_path, primary_button, style::palette};

pub(super) struct Draft {
    path: PathBuf,
    title: String,
    description: String,
    state: State,
    file_notice: Option<(bool, String)>,
}

enum State {
    Ready,
    Sending,
    Sent(Submitted),
    Failed(String),
}

impl Draft {
    pub(super) fn new(path: PathBuf) -> Self {
        Self {
            path,
            title: String::new(),
            description: String::new(),
            state: State::Ready,
            file_notice: None,
        }
    }
}

impl Desktop {
    pub(super) fn prepare_diagnostic(&mut self, ctx: &egui::Context) {
        if self.preparing_report || self.report.is_some() {
            return;
        }
        self.preparing_report = true;
        let log = self.host.log.clone();
        self.submit(ctx, async move {
            Event::Report(
                tokio::task::spawn_blocking(move || log.prepare_report())
                    .await
                    .map_err(Into::into)
                    .and_then(|result| result.map_err(Into::into)),
            )
        });
    }

    pub(super) fn finish_diagnostic(&mut self, result: Result<Submitted>) {
        let Some(draft) = &mut self.report else {
            return;
        };
        draft.state = match result {
            Ok(issue) => {
                self.activity.diagnostic(true, &self.host.log);
                self.host
                    .log
                    .info("relatório", "Relatório enviado ao serviço de diagnóstico.");
                State::Sent(issue)
            }
            Err(error) => {
                let message = format!("Falha ao enviar o relatório · {error}");
                self.host.log.warn("relatório", &message);
                State::Failed(message)
            }
        };
    }

    pub(super) fn report_window(&mut self, ctx: &egui::Context) {
        let Some(draft) = &mut self.report else {
            return;
        };
        let sending = matches!(draft.state, State::Sending);
        let sent = matches!(draft.state, State::Sent(_));
        let availability = report::availability();
        let response = egui::Modal::new(egui::Id::new("diagnostic-report")).show(ctx, |ui| {
            ui.set_width((ctx.screen_rect().width() - 56.0).clamp(300.0, 490.0));
            ui.heading("Relatório de diagnóstico");
            ui.label("O envio inclui a descrição, os dados técnicos do sistema e os eventos recentes sanitizados. A issue pode ficar pública.");
            ui.separator();
            ui.add_enabled(!sending && !sent,
                egui::TextEdit::singleline(&mut draft.title)
                    .hint_text("Título curto (opcional)")
                    .char_limit(120)
                    .desired_width(f32::INFINITY));
            ui.label(RichText::new("O que aconteceu?").strong());
            ui.add_enabled(!sending && !sent, egui::TextEdit::multiline(&mut draft.description)
                .hint_text("Descreva o erro e o que você esperava que acontecesse.")
                .char_limit(1_600)
                .desired_rows(5)
                .desired_width(f32::INFINITY));
            if let Err(error) = &availability {
                ui.weak(error.to_string());
            }
            match &draft.state {
                State::Ready => {}
                State::Sending => {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label("Enviando relatório…");
                    });
                }
                State::Sent(issue) => {
                    ui.colored_label(palette(ctx).accent, "Relatório enviado. A issue foi criada.");
                    ui.horizontal_wrapped(|ui| {
                        ui.hyperlink_to(&issue.issue_url, &issue.issue_url);
                        if ui.small_button("Copiar link").clicked() {
                            ctx.copy_text(issue.issue_url.clone());
                        }
                    });
                }
                State::Failed(error) => {
                    ui.colored_label(ui.visuals().error_fg_color, error);
                }
            }
            ui.separator();
            ui.weak("Cópia local salva");
            ui.label(draft.path.to_string_lossy());
            if let Some((ok, message)) = &draft.file_notice {
                let color = if *ok { palette(ctx).accent } else { ui.visuals().error_fg_color };
                ui.colored_label(color, message);
            }
            ui.horizontal_wrapped(|ui| {
                if ui.button("Abrir arquivo").clicked() {
                    draft.file_notice = open_path(&draft.path).err().map(|error| (false, format!("Falha ao abrir o arquivo · {error}")));
                }
                if ui.button("Copiar caminho").clicked() {
                    ctx.copy_text(draft.path.to_string_lossy().into_owned());
                }
                if ui.add_enabled(!sending && !sent && !draft.description.trim().is_empty(),
                    egui::Button::new("Salvar descrição na cópia")).clicked() {
                    draft.file_notice = Some(match report::save_description(&draft.path, &draft.description) {
                        Ok(()) => (true, "Descrição salva na cópia local.".into()),
                        Err(error) => (false, error.to_string()),
                    });
                }
            });
            ui.add_space(4.0);
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let can_send = !sending && !sent && availability.is_ok() && !draft.description.trim().is_empty();
                let send = ui.add_enabled(can_send, primary_button(ui, if sending { "Enviando…" } else { "Enviar relatório" })).clicked();
                let close = ui.add_enabled(!sending, egui::Button::new("Fechar").min_size(Vec2::new(0.0, 30.0))).clicked();
                (send, close)
            }).inner
        });
        if !sending && (response.inner.1 || response.should_close()) {
            self.report = None;
            return;
        }
        if response.inner.0 {
            let title = draft.title.clone();
            let description = draft.description.clone();
            let path = draft.path.clone();
            draft.state = State::Sending;
            self.submit(ctx, async move {
                Event::ReportSubmitted(
                    tokio::task::spawn_blocking(move || {
                        report::submit(&title, &description, &path)
                    })
                    .await
                    .map_err(Into::into)
                    .and_then(|result| result),
                )
            });
        }
    }
}
