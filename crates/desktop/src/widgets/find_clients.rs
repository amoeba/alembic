use std::sync::mpsc::{Receiver, TryRecvError, channel};

use eframe::egui::{Response, RichText, Ui, Widget};
use libalembic::scanner::{self, Discovery};

use super::components::shared_settings;

/// A button that looks for installed clients, and a list of what it found to add from.
#[derive(Default)]
pub struct FindClients {
    scan: Option<Receiver<Discovery>>,
    discovery: Option<Discovery>,
}

impl FindClients {
    /// Scan in the background, because it can take a few seconds.
    fn start(&mut self, ui: &Ui) {
        let (sender, receiver) = channel();
        let ctx = ui.ctx().clone();
        std::thread::spawn(move || {
            let _ = sender.send(scanner::discover());
            ctx.request_repaint();
        });
        self.scan = Some(receiver);
    }

    fn finish(&mut self) {
        match self.scan.as_ref().map(Receiver::try_recv) {
            Some(Ok(discovery)) => {
                self.discovery = Some(discovery);
                self.scan = None;
            }
            Some(Err(TryRecvError::Disconnected)) => self.scan = None,
            Some(Err(TryRecvError::Empty)) | None => {}
        }
    }
}

impl Widget for &mut FindClients {
    fn ui(self, ui: &mut Ui) -> Response {
        self.finish();
        ui.vertical(|ui| {
            ui.add_enabled_ui(self.scan.is_none(), |ui| {
                if ui.button("Find Clients").clicked() {
                    self.start(ui);
                }
            });
            if self.scan.is_some() {
                ui.label("Looking for Asheron's Call...");
                return;
            }
            let (Some(discovery), Some(settings)) = (&self.discovery, shared_settings(ui)) else {
                return;
            };
            let mut settings = settings.lock().unwrap();

            for prefix in &discovery.without_wine {
                ui.label(format!(
                    "Found a client in {}, but not the Wine that runs it.",
                    prefix.display()
                ));
            }
            if discovery.clients.is_empty() && discovery.without_wine.is_empty() {
                ui.label("No clients found.");
            }
            for found in &discovery.clients {
                ui.horizontal(|ui| {
                    if settings.find_client(&found.config).is_some() {
                        ui.add_enabled_ui(false, |ui| ui.button("Added"));
                    } else if ui.button("Add").clicked() {
                        settings.use_client(found.config.clone());
                        let _ = settings.save();
                    }
                    ui.label(found.config.name());
                    if let Some(warning) = found.warning() {
                        ui.label(RichText::new(warning).weak());
                    }
                });
            }
        })
        .response
    }
}
