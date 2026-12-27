use eframe::egui::{self, Align, Layout, Response, Ui, Widget};

use super::{
    components::{ClientPicker, DllPicker, open_page, shared_settings},
    find_clients::FindClients,
};
use crate::application::AppPage;

#[derive(Clone, Copy, Default, PartialEq)]
enum Page {
    #[default]
    Start,
    Client,
    Done,
}

/// First-time setup. Finishing and skipping are both remembered, so it's only shown once.
#[derive(Default)]
pub struct Wizard {
    page: Page,
    find_clients: FindClients,
}

impl Wizard {
    fn close(&self, ui: &Ui) {
        if let Some(settings) = shared_settings(ui) {
            let mut settings = settings.lock().unwrap();
            settings.is_configured = true;
            let _ = settings.save();
        }
        open_page(ui, AppPage::Main);
    }

    fn controls(&mut self, ui: &mut Ui) {
        let (back, next) = match self.page {
            Page::Start => (None, Some(Page::Client)),
            Page::Client => (Some(Page::Start), Some(Page::Done)),
            Page::Done => (Some(Page::Client), None),
        };
        ui.horizontal(|ui| {
            if next.is_some() && ui.button("Skip Setup").clicked() {
                self.close(ui);
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                match next {
                    Some(next) => {
                        if ui.button("Continue").clicked() {
                            self.page = next;
                        }
                    }
                    None => {
                        if ui.button("Finish").clicked() {
                            self.close(ui);
                        }
                    }
                }
                if let Some(back) = back
                    && ui.button("Back").clicked()
                {
                    self.page = back;
                }
            });
        });
    }

    fn client_page(&mut self, ui: &mut Ui) {
        ui.heading("Setup");
        ui.add_space(16.0);
        ui.add(&mut self.find_clients);

        let has_client = shared_settings(ui)
            .is_some_and(|settings| !settings.lock().unwrap().clients.is_empty());
        if has_client {
            ui.add_space(16.0);
            ui.horizontal(|ui| {
                ui.label("Client");
                ui.add(&mut ClientPicker {});
            });
            ui.horizontal(|ui| {
                ui.label("DLL");
                ui.add(&mut DllPicker {});
            });
        }
        ui.add_space(16.0);
        ui.label("You can change this, or add clients and DLLs by hand, in Settings.");
    }
}

impl Widget for &mut Wizard {
    fn ui(self, ui: &mut Ui) -> Response {
        ui.vertical(|ui| {
            egui::Panel::bottom("wizard_controls")
                .resizable(false)
                .show_separator_line(false)
                .show(ui, |ui| self.controls(ui));

            egui::CentralPanel::default().show(ui, |ui| match self.page {
                Page::Start => {
                    ui.centered_and_justified(|ui| ui.heading("Welcome to Alembic!"));
                }
                Page::Client => {
                    egui::ScrollArea::vertical().show(ui, |ui| self.client_page(ui));
                }
                Page::Done => {
                    ui.heading("Setup");
                    ui.add_space(16.0);
                    ui.label("Alembic is currently in beta and is really only meant to be a prototype. Things may not work as expected. Bug reports and feature requests are welcome.");
                }
            });
        })
        .response
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use egui::{Event, Modifiers, PointerButton, Pos2, RawInput, Rect, Shape, vec2};
    use libalembic::client_config::{LaunchCommand, WineClientConfig};
    use libalembic::settings::{AlembicSettings, ClientConfigType};

    use super::*;

    /// Run a frame, and return the text that was drawn and where.
    fn frame(ctx: &egui::Context, wizard: &mut Wizard, events: Vec<Event>) -> Vec<(String, Pos2)> {
        let input = RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(640.0, 480.0))),
            events,
            ..Default::default()
        };
        let mut output = ctx.run_ui(input, |ui| {
            egui::CentralPanel::default().show(ui, |ui| ui.add(&mut *wizard));
        });
        // There's no screen to put textures on.
        output.textures_delta.clear();
        let shapes = output.shapes.into_iter();
        shapes
            .filter_map(|clipped| match clipped.shape {
                Shape::Text(text) => {
                    let center = text.visual_bounding_rect().center();
                    Some((text.galley.text().to_string(), center))
                }
                _ => None,
            })
            .collect()
    }

    /// Click some text, and return what's drawn afterwards.
    fn click(ctx: &egui::Context, wizard: &mut Wizard, text: &str) -> Vec<String> {
        let drawn = frame(ctx, wizard, vec![]);
        let Some((_, pos)) = drawn.iter().find(|(drawn, _)| drawn == text) else {
            panic!("{text} isn't in {drawn:?}");
        };
        let button = |pressed| Event::PointerButton {
            pos: *pos,
            button: PointerButton::Primary,
            pressed,
            modifiers: Modifiers::NONE,
        };
        frame(ctx, wizard, vec![Event::PointerMoved(*pos), button(true)]);
        frame(ctx, wizard, vec![button(false)]);
        let drawn = frame(ctx, wizard, vec![]);
        drawn.into_iter().map(|(text, _)| text).collect()
    }

    #[test]
    fn goes_through_every_page() {
        let ctx = egui::Context::default();
        let mut settings = AlembicSettings::new();
        settings.use_client(ClientConfigType::Wine(WineClientConfig {
            name: "My client".into(),
            client_path: r"C:\AC\acclient.exe".into(),
            launch_command: LaunchCommand::new("wine"),
            dlls: vec![],
            selected_dll: None,
        }));
        let settings = Arc::new(Mutex::new(settings));
        ctx.data_mut(|data| data.insert_persisted(egui::Id::unique("settings"), settings));

        let mut wizard = Wizard::default();
        frame(&ctx, &mut wizard, vec![]);
        let drawn = click(&ctx, &mut wizard, "Continue");
        for text in ["Find Clients", "My client", "No DLLs", "Skip Setup"] {
            assert!(drawn.iter().any(|drawn| drawn == text), "{text}: {drawn:?}");
        }
        let drawn = click(&ctx, &mut wizard, "Continue");
        assert!(drawn.iter().any(|drawn| drawn == "Finish"));
        assert!(!drawn.iter().any(|drawn| drawn == "Skip Setup"));
        let drawn = click(&ctx, &mut wizard, "Back");
        assert!(drawn.iter().any(|drawn| drawn == "Find Clients"));
    }
}
