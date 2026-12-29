//! Settings window. Runs as its own process, so the recorder never carries a UI toolkit in memory.
use super::app::{open_path, Status, CLASS, WM_SAVE, WM_STATUS};
use crate::config::*;
use eframe::egui::{self, Color32, RichText};
use std::path::PathBuf;
use std::time::{Duration, Instant};
use windows::Win32::Foundation::*;
use windows::Win32::UI::WindowsAndMessaging::*;

const GREEN: Color32 = Color32::from_rgb(98, 190, 84);

struct Ui {
    cfg: Config,
    status: Option<Status>,
    polled: Instant,
    clips: Vec<(PathBuf, String)>,
    listening: bool,
    note: Option<String>,
}

fn recorder() -> Option<HWND> {
    unsafe { FindWindowW(CLASS, None).ok() }
}

fn query() -> Option<Status> {
    let mut out = 0usize;
    unsafe { SendMessageTimeoutW(recorder()?, WM_STATUS, WPARAM(0), LPARAM(0), SMTO_ABORTIFHUNG, 200, Some(&mut out)) };
    Status::unpack(out as u64)
}

fn list_clips(dir: &PathBuf) -> Vec<(PathBuf, String)> {
    let mut v: Vec<_> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.path().extension().is_some_and(|x| x == "mp4"))
        .filter_map(|e| {
            let m = e.metadata().ok()?;
            Some((m.modified().ok()?, e.path(), format!("{:.0} MB", m.len() as f64 / 1e6)))
        })
        .collect();
    v.sort_by(|a, b| b.0.cmp(&a.0));
    v.into_iter().take(50).map(|(_, p, s)| (p, s)).collect()
}

/// Turn a key press into the text stored in settings, if it makes a usable hotkey.
fn hotkey_from(i: &egui::InputState) -> Option<String> {
    let (key, m) = i.events.iter().find_map(|e| match e {
        egui::Event::Key { key, pressed: true, modifiers, .. } => Some((*key, *modifiers)),
        _ => None,
    })?;
    let mut s = String::new();
    for (on, name) in [(m.ctrl, "Ctrl+"), (m.alt, "Alt+"), (m.shift, "Shift+")] {
        if on {
            s += name;
        }
    }
    s += key.name();
    parse_hotkey(&s).map(|_| s)
}

fn choices<T: PartialEq + Copy>(ui: &mut egui::Ui, value: &mut T, options: &[(T, &str)]) {
    ui.horizontal(|ui| {
        for (v, name) in options {
            ui.selectable_value(value, *v, *name);
        }
    });
}

impl eframe::App for Ui {
    fn update(&mut self, ctx: &egui::Context, _: &mut eframe::Frame) {
        if self.polled.elapsed() > Duration::from_millis(900) {
            self.polled = Instant::now();
            self.status = query();
            self.clips = list_clips(&self.cfg.folder);
        }
        ctx.request_repaint_after(Duration::from_secs(1));
        let before = self.cfg.clone();

        if self.listening {
            if let Some(k) = ctx.input(hotkey_from) {
                self.cfg.hotkey = k;
                self.listening = false;
            } else if ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
                self.listening = false;
            }
        }

        egui::TopBottomPanel::top("status").show(ctx, |ui| {
            ui.add_space(12.0);
            ui.horizontal(|ui| {
                let (color, head, detail) = match self.status {
                    None => (Color32::GRAY, "Recorder is not running".to_string(), "Start Clip+ again to record.".to_string()),
                    Some(s) if s.state == 1 => (
                        GREEN,
                        format!("Ready: the last {} seconds are held", s.secs),
                        // Long clips at high quality can hit the memory cap; say so instead of quietly saving less.
                        if s.ram_mb as u32 * 100 > self.cfg.max_ram_mb * 95 && (s.secs as u32) < self.cfg.seconds {
                            format!("Memory limit ({} MB) reached: pick a shorter clip or lower quality for the full length", self.cfg.max_ram_mb)
                        } else {
                            format!("Game at {} fps, {} MB of memory, {} frames dropped", s.fps, s.ram_mb, s.dropped)
                        },
                    ),
                    Some(s) if s.state == 2 => (Color32::from_rgb(220, 90, 70), "Can't record".into(), last_problem()),
                    Some(_) => (Color32::from_rgb(220, 170, 60), "Waiting for Minecraft".into(), "Recording starts by itself when the game opens.".into()),
                };
                let (r, _) = ui.allocate_exact_size(egui::vec2(18.0, 18.0), egui::Sense::hover());
                ui.painter().rect_filled(r.shrink(3.0), 0.0, color);
                ui.vertical(|ui| {
                    ui.label(RichText::new(head).size(17.0).strong());
                    ui.label(RichText::new(detail).weak());
                });
                let ready = self.status.is_some_and(|s| s.state == 1);
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.add_enabled(ready, egui::Button::new("Save clip now")).clicked() {
                        if let Some(h) = recorder() {
                            unsafe {
                                let _ = PostMessageW(Some(h), WM_SAVE, WPARAM(0), LPARAM(0));
                            }
                        }
                    }
                });
            });
            ui.add_space(12.0);
        });

        egui::CentralPanel::default().show(ctx, |ui| {
            egui::ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
                ui.add_space(6.0);
                egui::Grid::new("settings").num_columns(2).spacing([28.0, 12.0]).show(ui, |ui| {
                    let c = &mut self.cfg;
                    ui.label("Clip hotkey");
                    ui.horizontal(|ui| {
                        let text = if self.listening { "Press a key…".to_string() } else { c.hotkey.clone() };
                        if ui.button(RichText::new(text).strong()).on_hover_text("Click, then press the new key").clicked() {
                            self.listening = !self.listening;
                        }
                        if self.status.is_some_and(|s| !s.hotkey_ok) {
                            ui.colored_label(Color32::from_rgb(220, 90, 70), "Another program uses this key");
                        }
                    });
                    ui.end_row();

                    ui.label("Clip length");
                    choices(ui, &mut c.seconds, &[(15, "15 s"), (30, "30 s"), (60, "1 min"), (120, "2 min"), (300, "5 min")]);
                    ui.end_row();

                    ui.label("Quality");
                    choices(ui, &mut c.quality, &[(Quality::High, "High"), (Quality::Ultra, "Ultra"), (Quality::Max, "Max (big files)")]);
                    ui.end_row();

                    ui.label("Frame rate");
                    choices(ui, &mut c.fps, &[(30, "30"), (60, "60"), (120, "120")]);
                    ui.end_row();

                    ui.label("Resolution");
                    choices(ui, &mut c.height, &[(0, "Same as game"), (1080, "1080p"), (1440, "1440p"), (2160, "4K")]);
                    ui.end_row();

                    ui.label("Format");
                    choices(ui, &mut c.codec, &[(Codec::Auto, "Best (HEVC)"), (Codec::H264, "H.264, plays anywhere"), (Codec::Av1, "AV1")]);
                    ui.end_row();

                    ui.label("Sound");
                    ui.vertical(|ui| {
                        choices(ui, &mut c.audio, &[(AudioSource::Game, "Minecraft only"), (AudioSource::Desktop, "Everything on the PC"), (AudioSource::Off, "None")]);
                        ui.checkbox(&mut c.mic, "Also record my microphone (kept on its own track)");
                    });
                    ui.end_row();

                    ui.label("Other");
                    ui.vertical(|ui| {
                        ui.checkbox(&mut c.cursor, "Show the mouse cursor in clips");
                        ui.checkbox(&mut c.sound, "Play a sound when a clip is saved");
                        ui.checkbox(&mut c.autostart, "Start Clip+ with Windows");
                    });
                    ui.end_row();
                });

                ui.add_space(10.0);
                ui.separator();
                ui.horizontal(|ui| {
                    ui.label(RichText::new("Clips").size(17.0).strong());
                    if ui.button("Open folder").clicked() {
                        let _ = std::fs::create_dir_all(&self.cfg.folder);
                        open_path(&self.cfg.folder);
                    }
                    if ui.button("Change folder…").clicked() {
                        if let Some(p) = pick_folder() {
                            self.cfg.folder = p;
                        }
                    }
                });
                if self.clips.is_empty() {
                    ui.label(RichText::new(format!("No clips yet. Press {} in game to save one.", self.cfg.hotkey)).weak());
                }
                for (p, size) in &self.clips {
                    ui.horizontal(|ui| {
                        if ui.link(p.file_stem().unwrap_or_default().to_string_lossy()).clicked() {
                            open_path(p);
                        }
                        ui.label(RichText::new(size).weak());
                    });
                }
                if let Some(n) = &self.note {
                    ui.colored_label(Color32::from_rgb(220, 90, 70), n);
                }
            });
        });

        if self.cfg != before {
            self.note = self.cfg.save().err().map(|e| format!("Settings could not be saved: {e}"));
        }
    }
}

fn last_problem() -> String {
    let log = std::fs::read_to_string(dir().join("clipplus.log")).unwrap_or_default();
    let line = log.lines().rev().find(|l| l.contains("can't record: ") || l.contains("recording stopped: "));
    line.and_then(|l| l.split_once(": ")).map_or("See clipplus.log.".into(), |x| x.1.to_string())
}

fn pick_folder() -> Option<PathBuf> {
    use windows::Win32::System::Com::*;
    use windows::Win32::UI::Shell::*;
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let d: IFileOpenDialog = CoCreateInstance(&FileOpenDialog, None, CLSCTX_ALL).ok()?;
        d.SetOptions(FOS_PICKFOLDERS | FOS_FORCEFILESYSTEM).ok()?;
        d.Show(None).ok()?;
        let name = d.GetResult().ok()?.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
        let p = name.to_string().ok().map(PathBuf::from);
        CoTaskMemFree(Some(name.0 as _));
        p
    }
}

pub fn run() -> i32 {
    let opt = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default().with_inner_size([640.0, 600.0]).with_min_inner_size([560.0, 400.0]),
        ..Default::default()
    };
    let r = eframe::run_native("Clip+ Settings", opt, Box::new(|cc| {
        cc.egui_ctx.set_theme(egui::Theme::Dark);
        cc.egui_ctx.all_styles_mut(|s| {
            s.visuals.selection.bg_fill = Color32::from_rgb(52, 104, 44);
            s.visuals.selection.stroke.color = Color32::WHITE;
            s.visuals.panel_fill = Color32::from_rgb(28, 30, 28);
            s.visuals.override_text_color = Some(Color32::from_rgb(222, 226, 220));
            s.spacing.button_padding = egui::vec2(9.0, 5.0);
            for f in s.text_styles.values_mut() {
                f.size *= 1.12;
            }
        });
        let cfg = Config::load();
        Ok(Box::new(Ui { status: query(), clips: list_clips(&cfg.folder), cfg, polled: Instant::now(), listening: false, note: None }))
    }));
    if let Err(e) = r {
        crate::log(&format!("settings window: {e}"));
        return 1;
    }
    0
}
