use eframe::egui::{self, Align, Layout, Response, Ui, Widget};

use crate::application::AppPage;

use super::{find_clients::FindClients, settings_clients_tab::SettingsClientsTab};

pub struct Settings {
    clients_tab: SettingsClientsTab,
}

impl Default for Settings {
    fn default() -> Self {
        Self::new()
    }
}

impl Settings {
    pub fn new() -> Self {
        Self {
            clients_tab: SettingsClientsTab {
                selected_index: None,
                find_clients: FindClients::default(),
            },
        }
    }
}

impl Widget for &mut Settings {
    fn ui(self, ui: &mut Ui) -> Response {
        ui.vertical(|ui| {
            egui::Panel::bottom("settings_controls")
                .resizable(false)
                .show_separator_line(false)
                .show(ui, |ui| {
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui.button("Done").clicked() {
                            ui.memory_mut(|mem| {
                                mem.data
                                    .insert_persisted(egui::Id::unique("app_page"), AppPage::Main)
                            });
                        }
                    });
                });

            egui::CentralPanel::default().show(ui, |ui| {
                ui.with_layout(Layout::top_down(Align::LEFT), |ui| {
                    ui.heading("Settings");
                    ui.add_space(16.0);
                    ui.add(&mut self.clients_tab);
                });
            });
        })
        .response
    }
}
