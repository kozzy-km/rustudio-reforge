//! Settings → Dev Log: the in-app console, memory breakdown and timings.
//!
//! On a phone there is no console and no cable. When something looks wrong the
//! person holding the device needs to read what the app thinks it is doing, and
//! send it to someone who can act on it. This page is that: four tabs, every
//! one with copy buttons, and a "Copy full report" that puts the whole thing on
//! the clipboard as plain text.
//!
//! The data comes from [`rustudio_core::dev_log`], which subsystems feed as they
//! work. Nothing here allocates per frame beyond laying out the visible rows.

use std::time::Instant;

use egui::{Color32, FontId, Rect, Sense, Ui, Vec2};
use rustudio_core::dev_log::{self as dl, Area, Level};

const FONT: f32 = 12.5;
const SMALL: f32 = 11.0;
/// How long the "Copied" confirmation stays up.
const TOAST: f32 = 1.8;

#[derive(Clone, Copy, PartialEq, Eq, Default)]
enum Tab {
    #[default]
    Console,
    Memory,
    Timings,
    Device,
}

impl Tab {
    const ALL: [Tab; 4] = [Tab::Console, Tab::Memory, Tab::Timings, Tab::Device];

    fn label(self) -> &'static str {
        match self {
            Tab::Console => "Console",
            Tab::Memory => "Memory",
            Tab::Timings => "Timings",
            Tab::Device => "Device",
        }
    }
}

#[derive(Default)]
pub struct DevLogPanel {
    tab: Tab,
    search: String,
    level: Option<Level>,
    area: Option<Area>,
    copied: Option<Instant>,
}

impl DevLogPanel {
    /// The whole page. Called from the settings dialog's grid.
    pub fn page(&mut self, ui: &mut Ui) {
        let t = crate::studio_ui::theme::current();
        ui.spacing_mut().item_spacing = Vec2::new(6.0, 8.0);
        ui.label(
            egui::RichText::new(rustudio_core::i18n::t("Dev Log"))
                .font(FontId::new(16.0, egui::FontFamily::Name("bold".into())))
                .color(t.text),
        );
        ui.label(
            egui::RichText::new(rustudio_core::i18n::t(
                "What the app is doing, and where its memory went. Tap a line to copy it.",
            ))
            .size(SMALL)
            .color(t.text_muted),
        );

        // Tab pills.
        ui.horizontal_wrapped(|ui| {
            for tab in Tab::ALL {
                let on = self.tab == tab;
                let label = rustudio_core::i18n::t(tab.label()).into_owned();
                let btn = egui::Button::new(
                    egui::RichText::new(label)
                        .size(FONT)
                        .color(if on { t.text_on_accent } else { t.text }),
                )
                .fill(if on { t.accent } else { t.pill_bg })
                .corner_radius(6.0);
                if ui.add(btn).clicked() {
                    self.tab = tab;
                }
            }
        });

        // The one action that matters when reporting a problem.
        ui.horizontal_wrapped(|ui| {
            if ui
                .button(egui::RichText::new(rustudio_core::i18n::t("Copy full report")).size(FONT))
                .clicked()
            {
                let text = dl::report_text();
                ui.ctx().copy_text(text);
                self.copied = Some(Instant::now());
            }
            #[cfg(target_os = "android")]
            if ui
                .button(egui::RichText::new(rustudio_core::i18n::t("Share report")).size(FONT))
                .clicked()
            {
                let text = dl::report_text();
                match crate::android::share::share_bytes("rforge-dev-log.txt", "text/plain", text.as_bytes()) {
                    Ok(()) => dl::event(Area::General, "Dev Log report shared"),
                    Err(e) => dl::warn(Area::General, format!("could not share the Dev Log report: {e}")),
                }
            }
            if let Some(at) = self.copied {
                if at.elapsed().as_secs_f32() < TOAST {
                    ui.label(
                        egui::RichText::new(rustudio_core::i18n::t("Copied"))
                            .size(SMALL)
                            .color(t.success),
                    );
                    ui.ctx().request_repaint_after(std::time::Duration::from_millis(200));
                }
            }
        });

        ui.separator();
        match self.tab {
            Tab::Console => self.console(ui),
            Tab::Memory => self.memory(ui),
            Tab::Timings => self.timings(ui),
            Tab::Device => self.device(ui),
        }
    }

    fn console(&mut self, ui: &mut Ui) {
        let t = crate::studio_ui::theme::current();
        ui.horizontal_wrapped(|ui| {
            ui.add(
                egui::TextEdit::singleline(&mut self.search)
                    .hint_text(rustudio_core::i18n::t("Search the log…"))
                    .font(FontId::proportional(FONT))
                    .desired_width(160.0),
            );
            let paused = dl::paused();
            let label = if paused { "Resume" } else { "Pause" };
            if ui.button(egui::RichText::new(rustudio_core::i18n::t(label)).size(FONT)).clicked() {
                dl::set_paused(!paused);
            }
            if ui.button(egui::RichText::new(rustudio_core::i18n::t("Clear")).size(FONT)).clicked() {
                dl::clear();
            }
        });

        // Level and area filters: chips, so a tap is enough on a phone.
        ui.horizontal_wrapped(|ui| {
            for level in [None, Some(Level::Info), Some(Level::Warn), Some(Level::Error)] {
                let on = self.level == level;
                let text = match level {
                    None => "All".to_string(),
                    Some(l) => l.label().to_string(),
                };
                let btn = egui::Button::new(
                    egui::RichText::new(rustudio_core::i18n::t(&text)).size(SMALL)
                        .color(if on { t.text_on_accent } else { t.text_dim }),
                )
                .fill(if on { t.accent } else { t.pill_bg })
                .corner_radius(5.0);
                if ui.add(btn).clicked() {
                    self.level = level;
                }
            }
        });
        ui.horizontal_wrapped(|ui| {
            let all = rustudio_core::i18n::t("All areas").into_owned();
            let btn = egui::Button::new(
                egui::RichText::new(all).size(SMALL)
                    .color(if self.area.is_none() { t.text_on_accent } else { t.text_dim }),
            )
            .fill(if self.area.is_none() { t.accent } else { t.pill_bg })
            .corner_radius(5.0);
            if ui.add(btn).clicked() {
                self.area = None;
            }
            for area in Area::ALL {
                let on = self.area == Some(area);
                let btn = egui::Button::new(
                    egui::RichText::new(rustudio_core::i18n::t(area.label())).size(SMALL)
                        .color(if on { t.text_on_accent } else { t.text_dim }),
                )
                .fill(if on { t.accent } else { t.pill_bg })
                .corner_radius(5.0);
                if ui.add(btn).clicked() {
                    self.area = Some(area);
                }
            }
        });

        let entries = dl::entries();
        let needle = self.search.to_lowercase();
        let shown: Vec<&dl::Entry> = entries
            .iter()
            .filter(|e| self.level.is_none_or(|l| e.level == l))
            .filter(|e| self.area.is_none_or(|a| e.area == a))
            .filter(|e| needle.is_empty() || e.text.to_lowercase().contains(&needle))
            .collect();

        ui.horizontal(|ui| {
            ui.label(
                egui::RichText::new(
                    rustudio_core::i18n::t("{n} lines")
                        .replace("{n}", &shown.len().to_string()),
                )
                .size(SMALL)
                .color(t.text_muted),
            );
            let dropped = dl::dropped();
            if dropped > 0 {
                ui.label(
                    egui::RichText::new(
                        rustudio_core::i18n::t("{n} older dropped")
                            .replace("{n}", &dropped.to_string()),
                    )
                    .size(SMALL)
                    .color(t.text_muted),
                );
            }
            if ui
                .button(egui::RichText::new(rustudio_core::i18n::t("Copy visible")).size(SMALL))
                .clicked()
            {
                let text = shown.iter().map(|e| e.line()).collect::<Vec<_>>().join("\n");
                ui.ctx().copy_text(text);
                self.copied = Some(Instant::now());
            }
        });

        // Newest last, scrolled to the bottom unless the person scrolled up.
        let rows = egui::ScrollArea::vertical()
            .id_salt("dev_log_console")
            .auto_shrink([false, false])
            .stick_to_bottom(true)
            .max_height(320.0)
            .show(ui, |ui| {
                ui.spacing_mut().item_spacing = Vec2::new(0.0, 1.0);
                let w = ui.available_width();
                for e in &shown {
                    let color = match e.level {
                        Level::Info => t.text_dim,
                        Level::Warn => t.warning,
                        Level::Error => t.danger,
                    };
                    let line = e.line();
                    let (r, resp) = ui.allocate_exact_size(Vec2::new(w, 18.0), Sense::click());
                    if resp.hovered() {
                        ui.painter().rect_filled(r, 3.0, t.hover);
                    }
                    paint_clipped(ui, r.shrink2(Vec2::new(4.0, 0.0)), &line, color);
                    if resp.clicked() {
                        ui.ctx().copy_text(line);
                        self.copied = Some(Instant::now());
                    }
                    resp.on_hover_text(rustudio_core::i18n::t("Tap to copy this line"));
                }
                if shown.is_empty() {
                    ui.label(
                        egui::RichText::new(rustudio_core::i18n::t("Nothing logged yet."))
                            .size(SMALL)
                            .color(t.text_muted),
                    );
                }
            });
        let _ = rows;
    }

    fn memory(&mut self, ui: &mut Ui) {
        let t = crate::studio_ui::theme::current();
        let (rows, rss, rest) = dl::mem_rows();
        ui.label(
            egui::RichText::new(
                rustudio_core::i18n::t("Resident memory: {size}")
                    .replace("{size}", &dl::fmt_bytes(rss)),
            )
            .font(FontId::new(14.0, egui::FontFamily::Name("bold".into())))
            .color(t.text),
        );
        ui.label(
            egui::RichText::new(rustudio_core::i18n::t(
                "What each part holds. The unattributed row is the rest of the process: allocator overhead, driver allocations and anything not yet instrumented.",
            ))
            .size(SMALL)
            .color(t.text_muted),
        );
        ui.add_space(4.0);
        let w = ui.available_width();
        let max = rows.iter().map(|r| r.bytes).max().unwrap_or(1).max(1);
        for r in &rows {
            let frac = (r.bytes as f32 / max as f32).clamp(0.0, 1.0);
            let (bar, _) = ui.allocate_exact_size(Vec2::new(w, 30.0), Sense::hover());
            let p = ui.painter().clone();
            p.rect_filled(bar, 4.0, t.panel_alt);
            if r.reported && frac > 0.0 {
                let fill = Rect::from_min_size(bar.min, Vec2::new(bar.width() * frac, bar.height()));
                p.rect_filled(fill, 4.0, t.accent.gamma_multiply(0.35));
            }
            // H1's rule: a pool nothing reports reads "not measured", never a
            // confident 0.0 MB that would send someone looking in the wrong place.
            let figure = if r.reported {
                dl::fmt_bytes(r.bytes)
            } else {
                rustudio_core::i18n::t("not measured").into_owned()
            };
            let label = format!("{}  ·  {}", r.name, figure);
            let colour = if r.reported { t.text } else { t.text_dim };
            paint_clipped(ui, bar.shrink2(Vec2::new(6.0, 0.0)), &label, colour);
            if !r.note.is_empty() {
                ui.label(egui::RichText::new(&r.note).size(SMALL).color(t.text_muted));
            }
        }
        let (r, _) = ui.allocate_exact_size(Vec2::new(w, 26.0), Sense::hover());
        ui.painter().rect_filled(r, 4.0, t.chrome);
        paint_clipped(
            ui,
            r.shrink2(Vec2::new(6.0, 0.0)),
            &format!("{}  ·  {}", rustudio_core::i18n::t("Unattributed"), dl::fmt_bytes(rest)),
            t.text_dim,
        );
        ui.add_space(4.0);
        if ui
            .button(egui::RichText::new(rustudio_core::i18n::t("Copy memory breakdown")).size(FONT))
            .clicked()
        {
            let mut text = format!("Resident (RSS): {}\n", dl::fmt_bytes(rss));
            for r in &rows {
                let figure = if r.reported {
                    dl::fmt_bytes(r.bytes)
                } else {
                    "not measured".to_string()
                };
                text.push_str(&format!("{:<22} {:>12}\n", r.name, figure));
            }
            text.push_str(&format!("{:<22} {:>10}\n", "Unattributed", dl::fmt_bytes(rest)));
            ui.ctx().copy_text(text);
            self.copied = Some(Instant::now());
        }
    }

    /// One Timings row, click to copy. `bench::format_total` builds the text, so
    /// the screen and the copied report cannot disagree about what a number is.
    fn timing_row(&mut self, ui: &mut Ui, w: f32, line: String) {
        let t = crate::studio_ui::theme::current();
        let (r, resp) = ui.allocate_exact_size(Vec2::new(w, 18.0), Sense::click());
        if resp.hovered() {
            ui.painter().rect_filled(r, 3.0, t.hover);
        }
        paint_clipped(ui, r.shrink2(Vec2::new(4.0, 0.0)), &line, t.text_dim);
        if resp.clicked() {
            ui.ctx().copy_text(line);
            self.copied = Some(Instant::now());
        }
    }

    fn timings(&mut self, ui: &mut Ui) {
        let t = crate::studio_ui::theme::current();
        ui.label(
            egui::RichText::new(rustudio_core::i18n::t(
                "Cumulative time per measured section since the app started. A section growing while the scene is still is work being repeated.",
            ))
            .size(SMALL)
            .color(t.text_muted),
        );
        // C2 is still unmeasured: these are the two sections to compare before
        // changing how a floating panel draws. Naming them here means the
        // comparison can be read off the phone, with no cable.
        ui.label(
            egui::RichText::new(rustudio_core::i18n::t(
                "Floating panels: compare ui_floating_body (drawn directly) with panel_capture + panel_replay (snapshot).",
            ))
            .size(SMALL)
            .color(t.text_dim),
        );
        // Totals only accumulate while this page is open (the switch in
        // app.rs), so the first look is empty by design and fills as the app
        // runs. Saying so beats a blank list that looks broken.
        ui.label(
            egui::RichText::new(rustudio_core::i18n::t(
                "Measuring while this page is open. Move around, open panels, switch tabs — the sections fill as they run.",
            ))
            .size(SMALL)
            .color(t.text_dim),
        );
        let (timings, counters) = rustudio_core::bench::split_totals();
        let w = ui.available_width();
        egui::ScrollArea::vertical()
            .id_salt("dev_log_timings")
            .auto_shrink([false, false])
            .max_height(320.0)
            .show(ui, |ui| {
                for (name, ms, calls) in &timings {
                    self.timing_row(ui, w, rustudio_core::bench::format_total(name, *ms, *calls));
                }
                if !counters.is_empty() {
                    ui.add_space(6.0);
                    ui.label(
                        egui::RichText::new(rustudio_core::i18n::t("Counters (mean reading, not milliseconds)"))
                            .size(SMALL)
                            .color(t.text_muted),
                    );
                    for (name, total, calls) in &counters {
                        self.timing_row(ui, w, rustudio_core::bench::format_total(name, *total, *calls));
                    }
                }
                if timings.is_empty() && counters.is_empty() {
                    ui.label(
                        egui::RichText::new(rustudio_core::i18n::t("No sections measured yet — interact with the app and they appear."))
                            .size(SMALL)
                            .color(t.text_muted),
                    );
                }
            });
        if ui
            .button(egui::RichText::new(rustudio_core::i18n::t("Copy timings")).size(FONT))
            .clicked()
        {
            let mut lines: Vec<String> = timings
                .iter()
                .map(|(n, ms, calls)| rustudio_core::bench::format_total(n, *ms, *calls))
                .collect();
            if !counters.is_empty() {
                lines.push(String::new());
                lines.push(rustudio_core::i18n::t("Counters (mean reading, not milliseconds)").to_string());
                for (n, total, calls) in &counters {
                    lines.push(rustudio_core::bench::format_total(n, *total, *calls));
                }
            }
            let text = lines.join("\n");
            ui.ctx().copy_text(text);
            self.copied = Some(Instant::now());
        }
    }

    fn device(&mut self, ui: &mut Ui) {
        let t = crate::studio_ui::theme::current();
        let rows = dl::device_rows();
        let w = ui.available_width();
        for (k, v) in &rows {
            let line = format!("{k}: {v}");
            let (r, resp) = ui.allocate_exact_size(Vec2::new(w, 20.0), Sense::click());
            if resp.hovered() {
                ui.painter().rect_filled(r, 3.0, t.hover);
            }
            paint_clipped(ui, r.shrink2(Vec2::new(4.0, 0.0)), &line, t.text_dim);
            if resp.clicked() {
                ui.ctx().copy_text(line);
                self.copied = Some(Instant::now());
            }
        }
        if rows.is_empty() {
            ui.label(
                egui::RichText::new(rustudio_core::i18n::t("No device facts recorded yet."))
                    .size(SMALL)
                    .color(t.text_muted),
            );
        }
        if ui.button(egui::RichText::new(rustudio_core::i18n::t("Copy device info")).size(FONT)).clicked() {
            let text = rows.iter().map(|(k, v)| format!("{k}: {v}")).collect::<Vec<_>>().join("\n");
            ui.ctx().copy_text(text);
            self.copied = Some(Instant::now());
        }
    }
}

/// One line of text, clipped to its rect, vertically centred. The console uses
/// a monospace family so timestamps and byte counts line up.
fn paint_clipped(ui: &Ui, r: Rect, text: &str, color: Color32) {
    let font = FontId::new(SMALL, egui::FontFamily::Monospace);
    let galley = ui.fonts_mut(|f| f.layout_no_wrap(text.to_string(), font, color));
    let pos = egui::pos2(r.min.x, r.center().y - galley.size().y / 2.0);
    ui.painter().with_clip_rect(r).galley(pos, galley, color);
}
