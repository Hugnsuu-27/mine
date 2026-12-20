#![cfg_attr(windows, windows_subsystem = "windows")]
mod core;

use core::{Config, Progress};
use eframe::egui;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

struct App {
    cfg: Config,
    prog: Arc<Progress>,
    busy: Arc<AtomicBool>,
    msg: Arc<Mutex<String>>,
    log: Arc<Mutex<Option<std::path::PathBuf>>>,
}

impl App {
    fn new(cc: &eframe::CreationContext<'_>) -> Self {
        // Font hệ thống Windows để hiển thị tiếng Việt chuẩn.
        for p in [r"C:\Windows\Fonts\segoeui.ttf", r"C:\Windows\Fonts\arial.ttf"] {
            if let Ok(bytes) = std::fs::read(p) {
                let mut fonts = egui::FontDefinitions::default();
                fonts.font_data.insert("sys".into(), Arc::new(egui::FontData::from_owned(bytes)));
                for fam in [egui::FontFamily::Proportional, egui::FontFamily::Monospace] {
                    fonts.families.entry(fam).or_default().insert(0, "sys".into());
                }
                cc.egui_ctx.set_fonts(fonts);
                break;
            }
        }
        cc.egui_ctx.set_visuals(egui::Visuals::dark());
        App {
            cfg: core::load_config(),
            prog: Arc::new(Progress::default()),
            busy: Arc::new(AtomicBool::new(false)),
            msg: Arc::new(Mutex::new(String::new())),
            log: Arc::new(Mutex::new(None)),
        }
    }

    fn start(&mut self, update: bool) {
        if self.busy.swap(true, Ordering::SeqCst) {
            return;
        }
        self.cfg.name = self.cfg.name.trim().to_string();
        if self.cfg.name.is_empty() {
            self.cfg.name = "Player".into();
        }
        core::save_config(&self.cfg);
        let (cfg, prog, busy, msg, logslot) =
            (self.cfg.clone(), self.prog.clone(), self.busy.clone(), self.msg.clone(), self.log.clone());
        *msg.lock().unwrap() = String::new();
        std::thread::spawn(move || {
            let r = (|| -> core::Res<String> {
                let prep = core::prepare(&cfg, update, &prog)?;
                *logslot.lock().unwrap() = Some(prep.log.clone());
                if !prep.notes.is_empty() {
                    *msg.lock().unwrap() = prep.notes.join("\n");
                }
                prog.set(0.97, "Đang mở game...");
                let (mut child, early) = core::launch(prep.cmd, 12)?;
                if let Some(code) = early {
                    return Err(format!("Game thoát sớm (mã {code}). Bấm \"Mở log\" để xem lỗi."));
                }
                if cfg.close_on_launch {
                    std::process::exit(0);
                }
                prog.set(1.0, "Game đang chạy");
                let _ = child.wait();
                Ok("Game đã đóng.".into())
            })();
            match r {
                Ok(m) => {
                    prog.set(0.0, m);
                }
                Err(x) => {
                    prog.set(0.0, "Lỗi");
                    let mut m = msg.lock().unwrap();
                    if !m.is_empty() {
                        m.push('\n');
                    }
                    m.push_str(&x);
                }
            }
            busy.store(false, Ordering::SeqCst);
        });
    }
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, _f: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        let busy = self.busy.load(Ordering::SeqCst);
        if busy {
            ctx.request_repaint_after(Duration::from_millis(150));
        }
        egui::CentralPanel::default().show(ui, |ui| {
            ui.heading("Lite Launcher");
            ui.label("Minecraft Java • Fabric • offline • siêu nhẹ");
            ui.add_space(8.0);

            egui::Grid::new("g").num_columns(2).spacing([10.0, 8.0]).show(ui, |ui| {
                ui.label("Tên nhân vật");
                ui.add_enabled(!busy, egui::TextEdit::singleline(&mut self.cfg.name).desired_width(260.0));
                ui.end_row();

                ui.label("Phiên bản MC");
                ui.add_enabled(!busy, egui::TextEdit::singleline(&mut self.cfg.version).desired_width(120.0));
                ui.end_row();

                ui.label("RAM cấp (MB)");
                ui.add_enabled(!busy, egui::Slider::new(&mut self.cfg.ram_mb, 2048..=8192).step_by(512.0));
                ui.end_row();

                ui.label("Server (IP:port)");
                ui.add_enabled(
                    !busy,
                    egui::TextEdit::singleline(&mut self.cfg.server)
                        .hint_text("vd 26.x.x.x:25565 — tự vào server")
                        .desired_width(260.0),
                );
                ui.end_row();
            });

            ui.add_space(6.0);
            ui.add_enabled_ui(!busy, |ui| {
                ui.checkbox(&mut self.cfg.fps_mods, "Tự cài mod tăng FPS (Sodium, Lithium, FerriteCore...)");
                ui.checkbox(&mut self.cfg.force_dgpu, "Ép chạy bằng card rời (RTX)");
                ui.checkbox(&mut self.cfg.use_zgc, "Dùng ZGC (đỡ giật khung hình, tốn RAM hơn)");
                ui.checkbox(&mut self.cfg.close_on_launch, "Đóng launcher khi game đã chạy (giải phóng RAM)");
            });

            ui.add_space(10.0);
            ui.horizontal(|ui| {
                let btn = egui::Button::new(egui::RichText::new("CHƠI NGAY").size(20.0).strong())
                    .fill(egui::Color32::from_rgb(30, 150, 90))
                    .min_size(egui::vec2(180.0, 44.0));
                if ui.add_enabled(!busy, btn).clicked() {
                    self.start(false);
                }
                if ui.add_enabled(!busy, egui::Button::new("Cập nhật mod/loader")).clicked() {
                    self.start(true);
                }
            });

            ui.add_space(8.0);
            let st = self.prog.status.lock().unwrap().clone();
            let fr = *self.prog.frac.lock().unwrap();
            if busy || fr > 0.0 {
                ui.add(egui::ProgressBar::new(fr).text(st.clone()));
            } else if !st.is_empty() {
                ui.label(st);
            }
            let m = self.msg.lock().unwrap().clone();
            if !m.is_empty() {
                ui.add_space(4.0);
                ui.colored_label(egui::Color32::from_rgb(255, 190, 90), m);
            }

            ui.add_space(8.0);
            ui.horizontal(|ui| {
                let d = core::Dirs::new(self.cfg.version.trim());
                if ui.button("Mở thư mục game").clicked() {
                    let _ = std::fs::create_dir_all(&d.instance);
                    open_path(&d.instance);
                }
                if ui.button("Mở thư mục mod").clicked() {
                    let _ = std::fs::create_dir_all(d.instance.join("mods"));
                    open_path(&d.instance.join("mods"));
                }
                if ui.button("Mở log").clicked() {
                    let p = d.instance.join("launcher_last.log");
                    open_path(&p);
                }
            });
        });
    }
}

fn open_path(p: &std::path::Path) {
    #[cfg(windows)]
    {
        let _ = std::process::Command::new("explorer").arg(p).spawn();
    }
    #[cfg(not(windows))]
    let _ = p;
}

fn main() -> eframe::Result<()> {
    let opts = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([520.0, 440.0])
            .with_resizable(false),
        ..Default::default()
    };
    eframe::run_native("Lite Launcher", opts, Box::new(|cc| Ok(Box::new(App::new(cc)))))
}
