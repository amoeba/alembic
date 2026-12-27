use std::sync::{Arc, Mutex};

use eframe::egui::{self, Layout, Response, Ui, Widget};
use libalembic::settings::AlembicSettings;

use crate::application::AppPage;

/// The settings that every widget shares. Always there once the app has started.
pub fn shared_settings(ui: &Ui) -> Option<Arc<Mutex<AlembicSettings>>> {
    ui.data_mut(|data| data.get_persisted(egui::Id::unique("settings")))
}

/// Switch the whole window to another page.
pub fn open_page(ui: &Ui, page: AppPage) {
    ui.data_mut(|data| data.insert_persisted(egui::Id::unique("app_page"), page));
}

pub fn centered_text(ui: &mut Ui, text: &str) -> Response {
    ui.with_layout(
        Layout::centered_and_justified(egui::Direction::TopDown),
        |ui| ui.label(text),
    )
    .response
}

pub struct AccountPicker {
    pub selected_server: Option<usize>,
}

impl Widget for &mut AccountPicker {
    fn ui(self, ui: &mut Ui) -> Response {
        if let Some(s) = ui.data_mut(|data| {
            data.get_persisted::<Arc<Mutex<AlembicSettings>>>(egui::Id::unique("settings"))
        }) {
            let mut settings = s.lock().unwrap();

            let account_names: Vec<String> = settings
                .accounts
                .iter()
                .filter(|account| {
                    self.selected_server.is_some()
                        && account.server_index == self.selected_server.unwrap()
                })
                .map(|account| account.username.clone())
                .collect();

            let selected_text = if !account_names.is_empty() {
                settings
                    .selected_account
                    .and_then(|index| account_names.get(index).cloned())
                    .unwrap_or_else(|| "Pick an account".to_string())
            } else {
                "Pick a server".to_string()
            };

            egui::ComboBox::from_id_salt("Account")
                .selected_text(selected_text)
                .show_ui(ui, |ui| {
                    for (index, name) in account_names.iter().enumerate() {
                        if ui
                            .selectable_value(
                                &mut settings.selected_account,
                                Some(index),
                                name.clone(),
                            )
                            .changed()
                        {
                            let _ = settings.save();
                        };
                    }
                })
                .response
        } else {
            ui.label("TODO: Bug, please report.")
        }
    }
}

pub struct ClientPicker {}

impl Widget for &mut ClientPicker {
    fn ui(self, ui: &mut Ui) -> Response {
        if let Some(s) = ui.data_mut(|data| {
            data.get_persisted::<Arc<Mutex<AlembicSettings>>>(egui::Id::unique("settings"))
        }) {
            let mut settings = s.lock().unwrap();

            let client_names: Vec<String> = settings
                .clients
                .iter()
                .map(|client| client.name().to_string())
                .collect();

            let selected_text = if !client_names.is_empty() {
                settings
                    .selected_client
                    .and_then(|index| client_names.get(index).cloned())
                    .unwrap_or_else(|| "Pick a client".to_string())
            } else {
                "No clients".to_string()
            };

            let truncated_text = if selected_text.len() > 20 {
                format!("{}...", &selected_text[..17])
            } else {
                selected_text
            };

            egui::ComboBox::from_id_salt("Client")
                .selected_text(truncated_text)
                .show_ui(ui, |ui| {
                    for (index, name) in client_names.iter().enumerate() {
                        if ui
                            .selectable_value(
                                &mut settings.selected_client,
                                Some(index),
                                name.clone(),
                            )
                            .changed()
                        {
                            let _ = settings.save();
                        };
                    }
                })
                .response
        } else {
            ui.label("TODO: Bug, please report.")
        }
    }
}

pub struct DllPicker {}

impl Widget for &mut DllPicker {
    fn ui(self, ui: &mut Ui) -> Response {
        if let Some(s) = ui.data_mut(|data| {
            data.get_persisted::<Arc<Mutex<AlembicSettings>>>(egui::Id::unique("settings"))
        }) {
            let mut settings = s.lock().unwrap();

            // Get the currently selected client
            if let Some(client_idx) = settings.selected_client {
                // Get DLLs for the selected client
                let dll_names: Vec<String> = settings
                    .get_client_dlls(client_idx)
                    .map(|dlls| dlls.iter().map(|dll| format!("{}", dll.dll_type)).collect())
                    .unwrap_or_default();

                let current_selected_dll = settings
                    .clients
                    .get(client_idx)
                    .and_then(|c| c.selected_dll());

                let selected_text = if !dll_names.is_empty() {
                    current_selected_dll
                        .and_then(|index| dll_names.get(index).cloned())
                        .unwrap_or_else(|| "No DLL selected".to_string())
                } else {
                    "No DLLs".to_string()
                };

                egui::ComboBox::from_id_salt("DLL")
                    .selected_text(selected_text)
                    .show_ui(ui, |ui| {
                        // Add option to deselect
                        let mut selected_none = current_selected_dll.is_none();
                        if ui
                            .selectable_value(&mut selected_none, true, "None")
                            .changed()
                        {
                            settings.select_dll_for_client(client_idx, None);
                            let _ = settings.save();
                        };

                        for (index, name) in dll_names.iter().enumerate() {
                            let mut selected = current_selected_dll == Some(index);
                            if ui
                                .selectable_value(&mut selected, true, name.clone())
                                .changed()
                            {
                                settings.select_dll_for_client(client_idx, Some(index));
                                let _ = settings.save();
                            };
                        }
                    })
                    .response
            } else {
                ui.label("Pick a client first".to_string())
            }
        } else {
            ui.label("TODO: Bug, please report.")
        }
    }
}

pub struct ServerPicker {}

impl Widget for &mut ServerPicker {
    fn ui(self, ui: &mut Ui) -> Response {
        if let Some(s) = ui.data_mut(|data| {
            data.get_persisted::<Arc<Mutex<AlembicSettings>>>(egui::Id::unique("settings"))
        }) {
            let mut settings = s.lock().unwrap();

            let server_names: Vec<String> = settings
                .servers
                .iter()
                .map(|server| server.name.clone())
                .collect();

            let selected_text = if !server_names.is_empty() {
                settings
                    .selected_server
                    .and_then(|index| server_names.get(index).cloned())
                    .unwrap_or_else(|| "Pick a server".to_string())
            } else {
                "No servers".to_string()
            };

            egui::ComboBox::from_id_salt("Server")
                .selected_text(selected_text)
                .show_ui(ui, |ui| {
                    for (index, name) in server_names.iter().enumerate() {
                        if ui
                            .selectable_value(
                                &mut settings.selected_server,
                                Some(index),
                                name.clone(),
                            )
                            .changed()
                        {
                            let _ = settings.save();
                        };
                    }
                })
                .response
        } else {
            ui.label("TODO: Bug, please report.")
        }
    }
}
