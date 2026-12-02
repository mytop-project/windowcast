//! Linux presentation and controls for a remote desktop.

use std::path::PathBuf;
use std::time::Duration;

use eframe::egui::{self, Event, Key, PointerButton as LocalButton};
use windowcast_client::desktop::{
    Backend, DesktopInput as Input, DesktopSession, PictureFormat, Preference, Requirements,
};
use windowcast_protocol::PointerButton;

pub fn run(args: &[String]) -> Result<(), String> {
    let mut args = args.iter();
    let address = args.next()
        .ok_or("usage: windowcast-app --open-desktop HOST [--protocol BACKEND] [--pair] [--no-audio] [--view-only] [--data-dir DIR]")?
        .to_owned();
    let mut data = windowcast_identity::app_dir();
    let mut preference = Preference::Auto;
    let mut required = Requirements::default();
    let mut pair = false;
    while let Some(argument) = args.next() {
        match argument.as_str() {
            "--protocol" => {
                preference = args.next().ok_or("--protocol needs a backend.")?.parse()?
            }
            "--data-dir" => {
                data = PathBuf::from(args.next().ok_or("--data-dir needs a directory.")?)
            }
            "--pair" => pair = true,
            "--no-audio" => required.audio = false,
            "--view-only" => required.input = false,
            _ => return Err(format!("Unknown Desktop option {argument}.")),
        }
    }
    let desktop = DesktopSession::open_host(&data, &address, preference, required, pair, |pin| {
        println!("Enter PIN {pin} on the host.");
    })?;
    let title = format!("Windowcast Desktop · {address}");
    eframe::run_native(
        &title,
        eframe::NativeOptions::default(),
        Box::new(move |_| Ok(Box::new(View::new(desktop, preference, address)))),
    )
    .map_err(|e| e.to_string())
}

pub(crate) struct View {
    desktop: Option<DesktopSession>,
    address: String,
    reconnecting: Option<Reconnect>,
    fullscreen: bool,
    muted: bool,
    close_requested: bool,
    preference: Preference,
    applied_preference: Preference,
    switch_error: Option<String>,
    texture: Option<egui::TextureHandle>,
    control: bool,
    modifiers: egui::Modifiers,
    video_error: Option<String>,
}

struct Reconnect {
    preference: Preference,
    result: std::sync::mpsc::Receiver<(DesktopSession, Result<(), String>)>,
}

impl View {
    fn new(desktop: DesktopSession, preference: Preference, address: String) -> Self {
        Self {
            desktop: Some(desktop),
            address,
            reconnecting: None,
            fullscreen: false,
            muted: false,
            close_requested: false,
            preference,
            applied_preference: preference,
            switch_error: None,
            texture: None,
            control: false,
            modifiers: egui::Modifiers::default(),
            video_error: None,
        }
    }

    fn release(&mut self) {
        if let Some(desktop) = &mut self.desktop {
            desktop.release_input();
        }
        self.modifiers = egui::Modifiers::default();
    }

    fn send_input(&mut self, event: Input) {
        if let Some(desktop) = &mut self.desktop {
            desktop.input(event);
        }
    }

    fn reconnect(&mut self, preference: Preference) {
        self.control = false;
        self.release();
        if let Some(mut desktop) = self.desktop.take() {
            let (send, result) = std::sync::mpsc::channel();
            self.reconnecting = Some(Reconnect { preference, result });
            self.switch_error = None;
            std::thread::spawn(move || {
                let result = desktop.switch(preference);
                let _ = send.send((desktop, result));
            });
        }
    }

    fn reconnect_result(&mut self) {
        let Some(pending) = &self.reconnecting else {
            return;
        };
        match pending.result.try_recv() {
            Ok((desktop, result)) => {
                if result.is_ok() {
                    self.applied_preference = pending.preference;
                    self.preference = pending.preference;
                    self.video_error = None;
                }
                if result.is_ok() || desktop.ended() {
                    self.texture = None;
                }
                self.switch_error = result.err();
                desktop.set_muted(self.muted);
                self.desktop = Some(desktop);
                self.reconnecting = None;
            }
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                self.reconnecting = None;
                self.switch_error = Some(
                    "Reconnect ended before a session was ready. Close and reopen Desktop.".into(),
                );
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => {}
        }
    }

    fn modifiers(&mut self, modifiers: egui::Modifiers) {
        for (keycode, before, after) in [
            (29, self.modifiers.ctrl, modifiers.ctrl),
            (42, self.modifiers.shift, modifiers.shift),
            (56, self.modifiers.alt, modifiers.alt),
        ] {
            if before != after {
                self.send_input(Input::Key {
                    keycode,
                    pressed: after,
                });
            }
        }
        self.modifiers = modifiers;
    }

    fn forward(&mut self, rect: egui::Rect, pos: Option<egui::Pos2>, events: Vec<Event>) {
        for event in events {
            match event {
                Event::PointerMoved(at) if rect.contains(at) => self.move_pointer(rect, at),
                Event::PointerButton {
                    pos,
                    button,
                    pressed,
                    ..
                } => {
                    let button = match button {
                        LocalButton::Primary => PointerButton::Left,
                        LocalButton::Secondary => PointerButton::Right,
                        LocalButton::Middle => PointerButton::Middle,
                        LocalButton::Extra1 => PointerButton::Back,
                        LocalButton::Extra2 => PointerButton::Forward,
                    };
                    if pressed && rect.contains(pos) {
                        self.move_pointer(rect, pos);
                        self.send_input(Input::Button { button, pressed });
                    } else if !pressed {
                        self.send_input(Input::Button { button, pressed });
                    }
                }
                Event::Key {
                    key,
                    physical_key,
                    pressed,
                    modifiers,
                    ..
                } => {
                    self.modifiers(modifiers);
                    if let Some(keycode) = evdev(physical_key.unwrap_or(key)) {
                        self.send_input(Input::Key { keycode, pressed });
                    }
                }
                Event::MouseWheel { unit, delta, .. }
                    if pos.is_some_and(|at| rect.contains(at)) =>
                {
                    let scale = match unit {
                        egui::MouseWheelUnit::Point => 1.0 / 40.0,
                        _ => 1.0,
                    };
                    self.send_input(Input::Scroll {
                        dx: delta.x * scale,
                        dy: delta.y * scale,
                    });
                }
                _ => {}
            }
        }
    }

    fn move_pointer(&mut self, rect: egui::Rect, at: egui::Pos2) {
        self.send_input(Input::PointerTo {
            x: (at.x - rect.min.x) / rect.width(),
            y: (at.y - rect.min.y) / rect.height(),
        });
    }
}

impl View {
    fn draw(&mut self, ctx: &egui::Context) {
        self.reconnect_result();
        let ended = self.desktop.as_ref().is_none_or(DesktopSession::ended);
        let control_at_frame_start = self.control;
        let release = ctx.input(|input| !input.focused || input.key_pressed(Key::F12));
        if ended || release {
            self.control = false;
            self.release();
        }
        if let Some(desktop) = self.desktop.as_mut() {
            if ended {
                desktop.disconnect();
                self.texture = None;
            }
        }
        if let Some(desktop) = self.desktop.as_mut().filter(|desktop| !desktop.ended()) {
            match desktop.next_picture() {
                Ok(Some(picture)) => {
                    let image = egui::ColorImage::from_rgb(picture.size, &picture.rgb);
                    if let Some(texture) = &mut self.texture {
                        texture.set(image, egui::TextureOptions::LINEAR);
                    } else {
                        self.texture =
                            Some(ctx.load_texture("desktop", image, egui::TextureOptions::LINEAR));
                    }
                    self.video_error = None;
                }
                Ok(None) => {}
                Err(error) => {
                    self.video_error = Some(error);
                    self.texture = None;
                    self.control = false;
                    self.release();
                }
            }
            ctx.request_repaint_after(Duration::from_millis(8));
        }
        if self.reconnecting.is_some() {
            ctx.request_repaint_after(Duration::from_millis(50));
        }

        egui::TopBottomPanel::top("controls").show(ctx, |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.strong(format!("{} · Desktop", self.address));
                if self.reconnecting.is_some() {
                    ui.label("Reconnecting…");
                } else if ended {
                    ui.colored_label(ui.visuals().warn_fg_color, "Disconnected");
                } else if self.control {
                    ui.label("Control on");
                } else {
                    ui.label("Viewing only");
                }
            });
            ui.horizontal_wrapped(|ui| {
                if self.control {
                    if ui.button("Release input").on_hover_text("F12").clicked() {
                        self.control = false;
                        self.release();
                    }
                } else {
                    let enable_control = ui.add_enabled(
                        !ended
                            && !release
                            && self.texture.is_some()
                            && self
                                .desktop
                                .as_ref()
                                .is_some_and(|desktop| desktop.requirements().input),
                        egui::Button::new("Enable control"),
                    );
                    if enable_control.clicked() {
                        enable_control.surrender_focus();
                        self.control = self
                            .desktop
                            .as_mut()
                            .is_some_and(DesktopSession::enable_input);
                    }
                }
                if let Some(desktop) = &self.desktop {
                    if desktop.requirements().audio
                        && !ended
                        && ui
                            .button(if self.muted { "Unmute" } else { "Mute" })
                            .clicked()
                    {
                        self.muted = !self.muted;
                        desktop.set_muted(self.muted);
                    }
                }
                if ui
                    .button(if self.fullscreen {
                        "Exit fullscreen"
                    } else {
                        "Fullscreen"
                    })
                    .clicked()
                {
                    self.fullscreen = !self.fullscreen;
                    ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(self.fullscreen));
                }
                if ended
                    && self.reconnecting.is_none()
                    && self.desktop.is_some()
                    && ui.button("Reconnect").clicked()
                {
                    self.reconnect(self.applied_preference);
                }
                if ui
                    .button(if ended { "Close viewer" } else { "Disconnect" })
                    .clicked()
                {
                    self.release();
                    self.control = false;
                    self.close_requested = true;
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                }
                ui.menu_button("Details", |ui| {
                    self.control = false;
                    self.release();
                    if let Some(desktop) = &self.desktop {
                        let selected = desktop.selection();
                        let picture_format = match selected.picture_format {
                            PictureFormat::Encoded(codec) => format!("{codec:?}"),
                            PictureFormat::Framebuffer => "Framebuffer".into(),
                        };
                        ui.strong(format!("{} · {picture_format}", selected.backend));
                        ui.label(selected.reason);
                        if let Some(texture) = &self.texture {
                            let [width, height] = texture.size();
                            ui.label(format!("{width} × {height}"));
                        }
                    }
                    protocol_preference(ui, &mut self.preference);
                    if ui
                        .add_enabled(
                            self.desktop.is_some(),
                            egui::Button::new("Switch and reconnect"),
                        )
                        .clicked()
                    {
                        self.reconnect(self.preference);
                        ui.close();
                    }
                });
            });
            if let Some(error) = &self.switch_error {
                ui.colored_label(ui.visuals().error_fg_color, error);
            } else if self.reconnecting.is_some() {
                ui.label("Opening the same desktop. Control stays off until you enable it.");
            } else if ended {
                ui.label(
                    "Reconnect to the same desktop. Your host applications may still be running.",
                );
            } else if let Some(error) = &self.video_error {
                ui.label(format!("Video decoder: {error}"));
            } else if self.texture.is_none() {
                ui.label("Waiting for the first picture…");
            }
            if let Some(desktop) = &mut self.desktop {
                if let Some(error) = desktop.audio_error() {
                    ui.label(format!("Audio unavailable: {error}"));
                } else if !desktop.requirements().audio {
                    ui.label("Opened without audio");
                } else if !ended {
                    ui.label(if self.muted {
                        "Audio muted"
                    } else if desktop.audio_received() {
                        "Audio sent to PipeWire"
                    } else {
                        "Waiting for desktop audio…"
                    });
                }
            }
        });
        egui::CentralPanel::default().show(ctx, |ui| {
            if !ended && self.reconnecting.is_none() {
                if let Some(texture) = &self.texture {
                    let original = texture.size_vec2();
                    let available = ui.available_size();
                    let scale = (available.x / original.x).min(available.y / original.y);
                    if scale > 0.0 {
                        let rect = ui
                            .add(egui::Image::new(texture).fit_to_exact_size(original * scale))
                            .rect;
                        if self.control && control_at_frame_start {
                            let (pos, events, modifiers) = ctx.input(|input| {
                                (
                                    input.pointer.hover_pos(),
                                    input.events.clone(),
                                    input.modifiers,
                                )
                            });
                            // Releasing or enabling control from local chrome
                            // must not send that same click or key to the host.
                            if ctx.wants_keyboard_input() {
                                self.control = false;
                                self.release();
                            } else {
                                self.forward(rect, pos, events);
                                self.modifiers(modifiers);
                            }
                        }
                    }
                }
            }
        });
    }
}

impl eframe::App for View {
    fn update(&mut self, ctx: &egui::Context, _: &mut eframe::Frame) {
        self.draw(ctx);
    }
}

fn protocol_preference(ui: &mut egui::Ui, preference: &mut Preference) {
    egui::ComboBox::from_label("Protocol preference")
        .selected_text(preference.to_string())
        .show_ui(ui, |ui| {
            ui.selectable_value(preference, Preference::Auto, "Auto");
            for backend in Backend::ALL {
                let option = Preference::Force(backend);
                if let Some(reason) = backend.unavailable_reason() {
                    ui.add_enabled(false, egui::Button::new(backend.to_string()))
                        .on_disabled_hover_text(reason);
                } else {
                    ui.selectable_value(preference, option, backend.to_string());
                }
            }
        });
}

enum Progress {
    Pairing(String),
    Finished(Result<DesktopSession, String>, Preference, String),
}

pub(crate) struct Launcher {
    data: PathBuf,
    pair: bool,
    preference: Preference,
    required: Requirements,
    pending: Option<std::sync::mpsc::Receiver<Progress>>,
    status: Option<String>,
    view: Option<View>,
}

impl Launcher {
    pub(crate) fn new(data: PathBuf) -> Self {
        Self {
            data,
            pair: false,
            preference: Preference::Auto,
            required: Requirements::default(),
            pending: None,
            status: None,
            view: None,
        }
    }

    pub(crate) fn controls(&mut self, ui: &mut egui::Ui, address: &str) {
        ui.horizontal_wrapped(|ui| {
            if ui
                .add_enabled(
                    !address.trim().is_empty() && self.pending.is_none() && self.view.is_none(),
                    egui::Button::new("Open Desktop"),
                )
                .clicked()
            {
                let address = address.trim().to_owned();
                let (send, receive) = std::sync::mpsc::channel();
                let data = self.data.clone();
                let pair = self.pair;
                let preference = self.preference;
                let required = self.required;
                self.pair = false;
                self.pending = Some(receive);
                self.status = Some("Checking Desktop availability…".into());
                std::thread::spawn(move || {
                    let result = DesktopSession::open_host(
                        &data,
                        &address,
                        preference,
                        required,
                        pair,
                        |pin| {
                            let _ = send.send(Progress::Pairing(pin.to_owned()));
                        },
                    );
                    let _ = send.send(Progress::Finished(result, preference, address));
                });
            }
            ui.menu_button("Desktop options", |ui| {
                protocol_preference(ui, &mut self.preference);
                ui.checkbox(&mut self.pair, "Pair this device");
                ui.checkbox(&mut self.required.audio, "Play audio");
                ui.checkbox(&mut self.required.input, "Allow keyboard and mouse");
            });
        });
        if let Some(status) = &self.status {
            ui.label(status);
        }
    }

    pub(crate) fn session_ui(&mut self, ui: &mut egui::Ui) -> bool {
        let mut close_view = false;
        if let Some(view) = &mut self.view {
            egui::Frame::group(ui.style()).show(ui, |ui| {
                ui.strong(format!("{} · Desktop", view.address));
                if view.reconnecting.is_some() {
                    ui.label("Reconnecting…");
                } else if view.desktop.as_ref().is_some_and(|desktop| desktop.ended()) {
                    ui.label("Disconnected");
                    if ui.button("Reconnect").clicked() {
                        view.reconnect(view.applied_preference);
                    }
                } else if view.desktop.is_some() {
                    ui.label(if view.control {
                        "Control on"
                    } else {
                        "Viewing only"
                    });
                }
                if let Some(error) = &view.switch_error {
                    ui.colored_label(ui.visuals().error_fg_color, error);
                }
                close_view = ui.button("Close Desktop").clicked();
            });
        } else if let Some(status) = &self.status {
            ui.label(status);
        }
        if close_view {
            // Dropping the session also releases any input still held on the host.
            self.view = None;
        }
        self.view.is_some() || self.pending.is_some()
    }

    pub(crate) fn update(&mut self, ctx: &egui::Context) {
        if let Some(pending) = &self.pending {
            match pending.try_recv() {
                Ok(Progress::Pairing(pin)) => {
                    self.status = Some(format!("Enter PIN {pin} on the host."));
                }
                Ok(Progress::Finished(result, preference, address)) => {
                    self.pending = None;
                    self.status = None;
                    match result {
                        Ok(desktop) => self.view = Some(View::new(desktop, preference, address)),
                        Err(error) => self.status = Some(error),
                    }
                }
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    self.pending = None;
                    self.status = Some("Desktop connection ended before opening.".into());
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => {}
            }
        }
        if let Some(view) = &mut self.view {
            let closed = ctx.show_viewport_immediate(
                egui::ViewportId::from_hash_of("remote desktop"),
                egui::ViewportBuilder::default().with_title("Windowcast Desktop"),
                |ctx, _| {
                    view.draw(ctx);
                    view.close_requested || ctx.input(|i| i.viewport().close_requested())
                },
            );
            if closed {
                self.view = None;
            }
        }
    }
}

// egui exposes physical letter and navigation keys independently of layout.
fn evdev(key: Key) -> Option<u32> {
    Some(match key {
        Key::A => 30,
        Key::B => 48,
        Key::C => 46,
        Key::D => 32,
        Key::E => 18,
        Key::F => 33,
        Key::G => 34,
        Key::H => 35,
        Key::I => 23,
        Key::J => 36,
        Key::K => 37,
        Key::L => 38,
        Key::M => 50,
        Key::N => 49,
        Key::O => 24,
        Key::P => 25,
        Key::Q => 16,
        Key::R => 19,
        Key::S => 31,
        Key::T => 20,
        Key::U => 22,
        Key::V => 47,
        Key::W => 17,
        Key::X => 45,
        Key::Y => 21,
        Key::Z => 44,
        Key::Num0 => 11,
        Key::Num1 => 2,
        Key::Num2 => 3,
        Key::Num3 => 4,
        Key::Num4 => 5,
        Key::Num5 => 6,
        Key::Num6 => 7,
        Key::Num7 => 8,
        Key::Num8 => 9,
        Key::Num9 => 10,
        Key::Escape => 1,
        Key::Backspace => 14,
        Key::Tab => 15,
        Key::Enter => 28,
        Key::Space => 57,
        Key::ArrowUp => 103,
        Key::ArrowLeft => 105,
        Key::ArrowRight => 106,
        Key::ArrowDown => 108,
        Key::Home => 102,
        Key::End => 107,
        Key::PageUp => 104,
        Key::PageDown => 109,
        Key::Insert => 110,
        Key::Delete => 111,
        _ => return None,
    })
}
