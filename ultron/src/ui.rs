//! The Ultron user interface.
//!
//! The layout is a "command console": a left column with the reactor core
//! and the status read-outs, a centre column with the conversation, and a
//! right column with the research/citation dossier. Everything is painted
//! with the Ultron theme — etched graphite panels, crimson reactor glow,
//! holographic grid and scan lines.

use egui::{Align, Layout, Pos2, RichText, ScrollArea, Stroke, TextEdit, Vec2};

use crate::app::{Tab, UltronApp};
use crate::theme::{self, UltronPalette};

/// The one-line description shown in the header and in the empty state.
///
/// The product is a **local-first personal intelligence system**, not an
/// assistant with a persona. There is no greeting and no "how may I serve
/// you" — the user searches, and Ultron searches back.
pub const TAGLINE: &str = "Local-first personal intelligence · no API key · no cloud";

/// Draw the whole UI.
pub fn draw(ctx: &egui::Context, app: &mut UltronApp) {
    let palette = app.palette();
    theme::apply(&palette, ctx);

    let frame = egui::Frame::new()
        .fill(palette.void)
        .inner_margin(egui::Margin::ZERO)
        .outer_margin(egui::Margin::ZERO)
        .stroke(Stroke::NONE);

    egui::CentralPanel::default()
        .frame(frame)
        .show(ctx, |ui| {
        let rect = ui.available_rect_before_wrap();
        paint_backdrop(ui.painter(), rect, &palette, app);

        ui.horizontal_top(|ui| {
            ui.add_space(10.0);
            header(ui, app, &palette);
            ui.add_space(10.0);
        });

        ui.add_space(6.0);

        ui.horizontal_top(|ui| {
            ui.add_space(10.0);
            ui.vertical(|ui| {
                ui.set_width(250.0);
                sidebar(ui, app, &palette);
            });
            ui.add_space(8.0);

            ui.vertical(|ui| {
                ui.set_min_height(ui.available_height() - 16.0);
                match app.tab {
                    Tab::Console => console(ui, app, &palette),
                    Tab::Research => research(ui, app, &palette),
                    Tab::Analysis => analysis(ui, app, &palette),
                    Tab::Corpus => corpus(ui, app, &palette),
                    Tab::Settings => settings(ui, app, &palette),
                }
            });
            ui.add_space(10.0);
        });
    });
}

/// Format a unix timestamp (seconds) as a local `dd/mm HH:MM` string.
fn format_timestamp(ts: i64) -> String {
    use chrono::{Local, TimeZone};
    match Local.timestamp_opt(ts, 0) {
        chrono::LocalResult::Single(dt) => dt.format("%d/%m %H:%M").to_string(),
        _ => ts.to_string(),
    }
}

/// Paint the holographic backdrop with the animated grid.
fn paint_backdrop(painter: &egui::Painter, rect: egui::Rect, palette: &UltronPalette, app: &UltronApp) {
    theme::paint_grid(
        painter,
        rect,
        app.config.theme.grid_density,
        palette,
        app.animation_phase * 12.0,
    );
    if app.config.theme.scanlines {
        theme::paint_scanlines(painter, rect, palette);
    }
}

/// The top bar with the reactor core and the greeting.
fn header(ui: &mut egui::Ui, app: &mut UltronApp, palette: &UltronPalette) {
    ui.horizontal(|ui| {
        let (rect, _) = ui.allocate_exact_size(Vec2::new(54.0, 54.0), egui::Sense::hover());
        theme::paint_reactor(
            ui.painter(),
            rect.center(),
            20.0,
            app.animation_phase,
            palette,
            app.config.theme.glow_intensity,
        );

        ui.vertical(|ui| {
            ui.add_space(4.0);
            ui.label(
                RichText::new("ULTRON")
                    .size(26.0)
                    .color(palette.accent_hot)
                    .strong(),
            );
            ui.label(
                RichText::new("PERSONAL INTELLIGENCE SYSTEM  •  v1.0")
                    .size(10.0)
                    .color(palette.text_dim),
            );
        });

        ui.add_space(16.0);

        // Live status chips.
        ui.vertical(|ui| {
            status_chip(ui, app, palette, "CORE", app.asr_ready);
            status_chip(ui, app, palette, "VOICE", app.tts_ready);
            status_chip(ui, app, palette, "NET", app.net_ready);
            status_chip(ui, app, palette, "CLAP", app.config.wake.clap_to_wake);
        });

        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            ui.add_space(4.0);
            if ui.button("✕").on_hover_text("Close (Ultron keeps running in the background)").clicked() {
                app.request_close();
            }
            if ui.button("—").on_hover_text("Minimize").clicked() {
                app.minimize();
            }
            ui.label(
                RichText::new(crate::ui::TAGLINE)
                    .size(11.0)
                    .color(palette.text_dim)
                    .italics(),
            );
        });
    });
}

/// A small status chip.
fn status_chip(ui: &mut egui::Ui, app: &UltronApp, palette: &UltronPalette, label: &str, ok: bool) {
    let color = if ok { palette.accent } else { palette.text_dim };
    ui.horizontal(|ui| {
        ui.label(
            RichText::new(if ok { "●" } else { "○" })
                .size(9.0)
                .color(color),
        );
        ui.label(
            RichText::new(label)
                .size(9.5)
                .color(if ok { palette.text } else { palette.text_dim }),
        );
    });
}

/// The left sidebar: reactor, mode switch and quick actions.
fn sidebar(ui: &mut egui::Ui, app: &mut UltronApp, palette: &UltronPalette) {
    let panel = panel_frame(ui, palette);

    panel.show(ui, |ui| {
        ui.label(
            RichText::new("REACTOR STATUS")
                .size(10.0)
                .color(palette.accent)
                .strong(),
        );
        ui.add_space(4.0);

        // Energy bar.
        let (rect, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 12.0), egui::Sense::hover());
        ui.painter().rect_filled(rect, 3, palette.panel_raised);
        let energy = if app.listening { 0.95 } else { 0.35 };
        let fill = egui::Rect::from_min_max(
            rect.min,
            egui::pos2(rect.min.x + rect.width() * energy, rect.max.y),
        );
        ui.painter().rect_filled(fill, 3, palette.accent);

        ui.add_space(6.0);
        ui.label(
            RichText::new(if app.listening {
                "LISTENING — clap twice to wake"
            } else {
                "Hidden in the tray — clap twice to open"
            })
            .size(10.0)
            .color(if app.listening { palette.accent } else { palette.text_dim }),
        );

        ui.add_space(10.0);
        ui.separator();
        ui.add_space(4.0);

        ui.label(RichText::new("MODULES").size(10.0).color(palette.accent).strong());
        ui.add_space(4.0);

        for (tab, label, hint) in [
            (Tab::Console, "🖥  CORE", "Fast lookup with citations"),
            (Tab::Research, "🔬  DEEP RESEARCH", "Multi-round, multi-source report"),
            (Tab::Analysis, "🧠  NEED ANALYSIS", "Ultron learns what you need"),
            (Tab::Corpus, "📚 CORPUS", "Reverse search over what you collected"),
            (Tab::Settings, "⚙  SETTINGS", "Appearance, voice and system"),
        ] {
            let selected = app.tab == tab;
            let color = if selected { palette.accent_hot } else { palette.text };
            let text = RichText::new(label).size(12.0).color(color);
            if selected {
                let response = ui.add(
                    egui::Button::new(text)
                        .fill(palette.accent.gamma_multiply(0.28))
                        .stroke(Stroke::new(1.0, palette.accent))
                        .corner_radius(3),
                );
                if response.clicked() {
                    app.tab = tab;
                }
            } else if ui.add(egui::Button::new(text).fill(palette.panel_raised)).clicked() {
                app.tab = tab;
            }
            if !hint.is_empty() {
                ui.label(RichText::new(hint).size(9.0).color(palette.text_dim));
            }
            ui.add_space(3.0);
        }

        ui.separator();
        ui.add_space(4.0);

        ui.label(RichText::new("SESSION").size(10.0).color(palette.accent).strong());
        ui.add_space(4.0);
        ui.label(
            RichText::new(format!("Questions: {}", app.profile.total))
                .size(10.0)
                .color(palette.text_dim),
        );
        ui.label(
            RichText::new(format!("Searches: {}", app.search_log.len()))
                .size(10.0)
                .color(palette.text_dim),
        );
        ui.label(
            RichText::new(format!("Citations: {}", app.total_citations()))
                .size(10.0)
                .color(palette.text_dim),
        );

        ui.add_space(8.0);
        if ui
            .add(
                egui::Button::new("🔊  TEST VOICE")
                    .fill(palette.panel_raised)
                    .stroke(Stroke::new(1.0, palette.border)),
            )
            .clicked()
        {
            app.test_voice();
        }
    });
}

/// Create the standard Ultron panel frame.
fn panel_frame(ui: &egui::Ui, palette: &UltronPalette) -> egui::Frame {
    let _ = ui;
    egui::Frame::new()
        .fill(palette.panel)
        .stroke(Stroke::new(1.0, palette.border))
        .corner_radius(4)
        .inner_margin(10.0f32)
        .outer_margin(egui::Margin::ZERO)
}

/// The main console: conversation, citations and the input box.
fn console(ui: &mut egui::Ui, app: &mut UltronApp, palette: &UltronPalette) {
    let height = ui.available_height();
    let panel = panel_frame(ui, palette);

    panel.show(ui, |ui| {
        ui.set_min_height(height - 22.0);

        // Header row.
        ui.horizontal(|ui| {
            ui.label(
                RichText::new("CORE CONSOLE")
                    .size(13.0)
                    .color(palette.accent_hot)
                    .strong(),
            );
            ui.add_space(8.0);
            if app.busy {
                ui.label(
                    RichText::new("⟳ searching…")
                        .size(10.0)
                        .color(palette.cold),
                );
            } else if let Some(ms) = app.last_elapsed_ms {
                ui.label(
                    RichText::new(format!("⏱ {ms} ms"))
                        .size(10.0)
                        .color(palette.text_dim),
                );
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui
                    .add(egui::Button::new("🗑"))
                    .on_hover_text("Clear the conversation")
                    .clicked()
                {
                    app.clear_conversation();
                }
                if ui
                    .add(egui::Button::new("🎤"))
                    .on_hover_text("Dictate with your voice")
                    .clicked()
                {
                    app.toggle_listening();
                }
            });
        });
        ui.separator();

        // Conversation.
        ScrollArea::vertical()
            .id_salt("conversation")
            .auto_shrink([false, false])
            .max_height(height - 150.0)
            .stick_to_bottom(true)
            .show(ui, |ui| {
                if app.messages.is_empty() {
                    ui.add_space(30.0);
                    ui.vertical_centered(|ui| {
                        let (rect, _) =
                            ui.allocate_exact_size(Vec2::new(64.0, 64.0), egui::Sense::hover());
                        theme::paint_reactor(
                            ui.painter(),
                            rect.center(),
                            24.0,
                            app.animation_phase,
                            palette,
                            app.config.theme.glow_intensity,
                        );
                        ui.add_space(8.0);
                        ui.label(
                            RichText::new(crate::ui::TAGLINE)
                                .size(14.0)
                                .color(palette.text)
                                .italics(),
                        );
                        ui.label(
                            RichText::new(
                                "Search the live web, or recall everything you have already collected.",
                            )
                            .size(11.0)
                            .color(palette.text_dim),
                        );
                    });
                }

                // Render the conversation without cloning the message vector on
                // every frame: move it out temporarily, draw, then put it back.
                let messages = std::mem::take(&mut app.messages);
                for message in &messages {
                    draw_message(ui, app, palette, message);
                }
                app.messages = messages;
            });

        ui.separator();

        // Input row.
        ui.horizontal(|ui| {
            let response = ui.add(
                TextEdit::singleline(&mut app.input)
                    .hint_text("Ask Ultron…  (Enter to send)")
                    .desired_width(ui.available_width() - 120.0)
                    .font(egui::TextStyle::Body),
            );
            if response.changed() {
                app.input_changed = true;
            }
            // A single-line `TextEdit` swallows Enter and reports it as a lost
            // focus. Ask for the raw key press *before* the widget is drawn so
            // the very first Enter is not consumed by the text editor.
            let enter_pressed = ui.input(|i| i.key_pressed(egui::Key::Enter));
            if enter_pressed {
                app.submit();
            }
            if app.listening {
                if ui
                    .add(
                        egui::Button::new("■")
                            .fill(palette.accent.gamma_multiply(0.45))
                            .stroke(Stroke::new(1.0, palette.accent)),
                    )
                    .on_hover_text("Stop listening")
                    .clicked()
                {
                    app.toggle_listening();
                }
            } else if ui
                .add(
                    egui::Button::new("🎤")
                        .fill(palette.panel_raised)
                        .stroke(Stroke::new(1.0, palette.border)),
                )
                .on_hover_text("Speak in English")
                .clicked()
            {
                app.toggle_listening();
            }
            if ui
                .add(
                    egui::Button::new("⚡")
                        .fill(palette.panel_raised)
                        .stroke(Stroke::new(1.0, palette.border)),
                )
                .on_hover_text("Deep research (multi-round, multi-source)")
                .clicked()
            {
                app.deep_requested = true;
                app.submit();
            }
        });

        if let Some(status) = &app.status_message {
            ui.add_space(4.0);
            ui.label(RichText::new(status).size(10.0).color(palette.warn));
        }
    });
}

/// Draw the corpus tab: a reverse search over everything Ultron collected.
///
/// This is the read side of the corpus. Every hit carries the query that
/// originally surfaced it, which is what makes the provenance visible.
fn corpus(ui: &mut egui::Ui, app: &mut UltronApp, palette: &UltronPalette) {
    let height = ui.available_height();
    let panel = panel_frame(ui, palette);

    panel.show(ui, |ui| {
        ui.set_min_height(height - 22.0);

        // Header row.
        ui.horizontal(|ui| {
            ui.label(
                RichText::new("CORPUS")
                    .size(13.0)
                    .color(palette.accent_hot)
                    .strong(),
            );
            ui.add_space(8.0);
            ui.label(
                RichText::new(format!("{} units", app.corpus_units))
                    .size(10.0)
                    .color(palette.text_dim),
            );
            if app.corpus_busy {
                ui.label(
                    RichText::new("⟳ searching…")
                        .size(10.0)
                        .color(palette.cold),
                );
            } else if let Some(ms) = app.corpus_elapsed_ms {
                ui.label(
                    RichText::new(format!("⏱ {ms} ms"))
                        .size(10.0)
                        .color(palette.text_dim),
                );
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui
                    .add(egui::Button::new("↻"))
                    .on_hover_text("Refresh the corpus statistics")
                    .clicked()
                {
                    app.refresh_corpus_stats();
                }
            });
        });
        ui.separator();

        // The search field.
        ui.horizontal(|ui| {
            let response = ui.add(
                TextEdit::singleline(&mut app.corpus_input)
                    .hint_text("Recall what Ultron already knows…  (Enter to search)")
                    .desired_width(ui.available_width() - 90.0)
                    .font(egui::TextStyle::Body),
            );
            // The single-line editor swallows Enter, so the raw key press is
            // read *before* the widget is drawn — otherwise the very first
            // Enter would be lost.
            let enter_pressed = ui.input(|i| i.key_pressed(egui::Key::Enter));
            if enter_pressed {
                app.reverse_search();
            }
            let _ = response;
            if ui
                .add(
                    egui::Button::new("🔍")
                        .fill(palette.panel_raised)
                        .stroke(Stroke::new(1.0, palette.border)),
                )
                .on_hover_text("Search the corpus")
                .clicked()
            {
                app.reverse_search();
            }
        });
        ui.separator();

        // The hits.
        ScrollArea::vertical()
            .id_salt("corpus_hits")
            .auto_shrink([false, false])
            .max_height(height - 150.0)
            .show(ui, |ui| {
                if app.corpus_hits.is_empty() {
                    ui.add_space(24.0);
                    ui.vertical_centered(|ui| {
                        if app.corpus_query.is_empty() {
                            ui.label(
                                RichText::new(
                                    "Every search Ultron runs is stored here, with the query that found it.",
                                )
                                .size(11.0)
                                .color(palette.text_dim),
                            );
                        } else {
                            ui.label(
                                RichText::new(format!(
                                    "Nothing in the corpus matches \"{}\".",
                                    app.corpus_query
                                ))
                                .size(11.0)
                                .color(palette.text_dim),
                            );
                        }
                    });
                    return;
                }

                for hit in &app.corpus_hits {
                    ui.add_space(6.0);
                    ui.horizontal(|ui| {
                        // The kind of the unit.
                        let kind_color = match hit.kind.as_str() {
                            "note" => palette.cold,
                            "memo" => palette.warn,
                            _ => palette.accent,
                        };
                        ui.label(
                            RichText::new(format!("[{}]", hit.kind))
                                .size(9.0)
                                .color(kind_color)
                                .strong(),
                        );
                        ui.label(
                            RichText::new(crate::search::truncate(&hit.title, 70))
                                .size(11.0)
                                .color(palette.text)
                                .strong(),
                        );
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            ui.label(
                                RichText::new(format!("{:.3}", hit.score))
                                    .size(9.0)
                                    .color(palette.text_dim),
                            );
                        });
                    });

                    if !hit.url.is_empty() {
                        ui.label(
                            RichText::new(crate::search::truncate(&hit.url, 90))
                                .size(9.0)
                                .color(palette.text_dim),
                        );
                    }

                    ui.label(
                        RichText::new(crate::search::truncate(&hit.snippet, 260))
                            .size(10.0)
                            .color(palette.text_dim),
                    );

                    // The provenance: which query surfaced this chunk.
                    if let Some(origin) = &hit.origin_query {
                        ui.label(
                            RichText::new(format!("↩ found by: \"{}\"", origin))
                                .size(9.0)
                                .color(palette.accent),
                        );
                    } else {
                        ui.label(
                            RichText::new("↩ captured directly")
                                .size(9.0)
                                .color(palette.text_dim),
                        );
                    }
                    ui.separator();
                }
            });
    });
}

/// Draw a single conversation message.
fn draw_message(
    ui: &mut egui::Ui,
    app: &UltronApp,
    palette: &UltronPalette,
    message: &crate::app::Message,
) {
    ui.add_space(6.0);
    let (role_text, role_color) = match message.role {
        crate::app::Role::User => ("YOU", palette.cold),
        crate::app::Role::Ultron => ("ULTRON", palette.accent),
        crate::app::Role::System => ("SYSTEM", palette.text_dim),
    };

    ui.horizontal(|ui| {
        ui.label(RichText::new(role_text).size(9.5).color(role_color).strong());
        ui.label(
            RichText::new(message.at.format("%H:%M:%S").to_string())
                .size(9.0)
                .color(palette.text_dim),
        );        if message.elapsed_ms > 0 {
            ui.label(
                RichText::new(format!("{} ms", message.elapsed_ms))
                    .size(9.0)
                    .color(palette.text_dim),
            );
        }
    });

    ui.scope(|ui| {
        ui.label(
            RichText::new(&message.text)
                .size(13.0)
                .color(palette.text)
                .monospace(),
        );
    });

    if !message.citations.is_empty() {
        ui.scope(|ui| {
            for (i, citation) in message.citations.iter().enumerate().take(6) {
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(format!("[{}]", i + 1))
                            .size(9.5)
                            .color(palette.accent),
                    );
                    ui.label(
                        RichText::new(&citation.title)
                            .size(10.5)
                            .color(palette.text_dim),
                    );
                    ui.label(
                        RichText::new(crate::net::host_of(&citation.url))
                            .size(9.5)
                            .color(palette.text_dim)
                            .italics(),
                    );
                });
            }
        });
    }
    let _ = app;
}

/// The deep-research tab.
fn research(ui: &mut egui::Ui, app: &mut UltronApp, palette: &UltronPalette) {
    let height = ui.available_height();
    let panel = panel_frame(ui, palette);

    panel.show(ui, |ui| {
        ui.set_min_height(height - 22.0);
        ui.horizontal(|ui| {
            ui.label(
                RichText::new("DEEP RESEARCH")
                    .size(13.0)
                    .color(palette.accent_hot)
                    .strong(),
            );
            ui.label(
                RichText::new("Multi-query fan-out -> gather -> score -> cited report")
                    .size(10.0)
                    .color(palette.text_dim),
            );
        });
        ui.separator();

        ui.horizontal(|ui| {
            ui.add(
                TextEdit::singleline(&mut app.research_input)
                    .hint_text("A question to research deeply…")
                    .desired_width(ui.available_width() - 130.0),
            );
            if ui
                .add(
                    egui::Button::new("🔬 RESEARCH")
                        .fill(palette.accent.gamma_multiply(0.30))
                        .stroke(Stroke::new(1.0, palette.accent)),
                )
                .clicked()
            {
                app.start_research();
            }
        });
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            ui.label(RichText::new("Rounds:").size(10.0).color(palette.text_dim));
            ui.add(
                egui::Slider::new(&mut app.config.search.deep_rounds, 1..=4)
                    .text("rounds")
            );
            ui.label(RichText::new("Parallel:").size(10.0).color(palette.text_dim));
            ui.add(
                egui::Slider::new(&mut app.config.search.deep_parallelism, 1..=6)
                    .text("parallel")
            );
            if ui
                .add(
                    egui::Button::new("⚙ LOG")
                        .fill(palette.panel_raised)
                        .stroke(Stroke::new(1.0, palette.border)),
                )
                .clicked()
            {
                app.tab = Tab::Analysis;
            }
        });

        ui.separator();

        ScrollArea::vertical()
            .id_salt("research")
            .auto_shrink([false, false])
            .max_height(height - 190.0)
            .show(ui, |ui| {
                if let Some(report) = &app.report {
                    ui.label(
                        RichText::new(format!("Question: {}", report.question))
                            .size(13.0)
                            .color(palette.accent_hot)
                            .strong(),
                    );
                    ui.label(
                        RichText::new(format!(
                            "{} rounds • {} sub-queries • {} sources • {} ms",
                            report.rounds,
                            report.sub_queries.len(),
                            report.sources.len(),
                            report.elapsed_ms
                        ))
                        .size(10.0)
                        .color(palette.text_dim),
                    );
                    ui.add_space(6.0);
                    ui.label(RichText::new(&report.summary).size(12.0).color(palette.text));
                    ui.add_space(8.0);

                    for section in &report.sections {
                        ui.label(
                            RichText::new(&section.heading)
                                .size(11.5)
                                .color(palette.cold)
                                .strong(),
                        );
                        ui.label(RichText::new(&section.body).size(11.0).color(palette.text));
                        ui.add_space(6.0);
                    }

                    ui.separator();
                    ui.label(
                        RichText::new("SOURCES USED")
                            .size(10.0)
                            .color(palette.accent)
                            .strong(),
                    );
                    for (i, source) in report.sources.iter().enumerate().take(20) {
                        ui.horizontal(|ui| {
                            ui.label(
                                RichText::new(format!("[{}]", i + 1))
                                    .size(9.5)
                                    .color(palette.accent),
                            );
                            ui.label(RichText::new(&source.title).size(10.5).color(palette.text));
                            ui.label(
                                RichText::new(crate::net::host_of(&source.url))
                                    .size(9.5)
                                    .color(palette.text_dim),
                            );
                        });
                    }
                } else {
                    ui.add_space(20.0);
                    ui.vertical_centered(|ui| {
                        ui.label(
                            RichText::new("No report yet.")
                                .size(13.0)
                                .color(palette.text_dim),
                        );
                        ui.label(
                            RichText::new(
                                "Deep research automatically expands your question into many \
                                 sub-queries, searches across multiple sources, scores the results \
                                 and writes a report with citations.",
                            )
                            .size(11.0)
                            .color(palette.text_dim),
                        );
                    });
                }
            });
    });
}

/// The need-analysis tab.
fn analysis(ui: &mut egui::Ui, app: &mut UltronApp, palette: &UltronPalette) {
    let height = ui.available_height();
    let panel = panel_frame(ui, palette);

    panel.show(ui, |ui| {
        ui.set_min_height(height - 22.0);
        ui.horizontal(|ui| {
            ui.label(
                RichText::new("NEED ANALYSIS")
                    .size(13.0)
                    .color(palette.accent_hot)
                    .strong(),
            );
            ui.label(
                RichText::new("Ultron learns your needs — fully local")
                    .size(10.0)
                    .color(palette.text_dim),
            );
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui
                    .add(egui::Button::new("🗑"))
                    .on_hover_text("Clear profile")
                    .clicked()
                {
                    app.reset_profile();
                }
            });
        });
        ui.separator();

        ScrollArea::vertical()
            .id_salt("analysis")
            .auto_shrink([false, false])
            .max_height(height - 120.0)
            .show(ui, |ui| {
                ui.label(
                    RichText::new(&app.profile.summary())
                        .size(12.0)
                        .color(palette.text),
                );
                ui.add_space(10.0);

                ui.label(
                    RichText::new("INTEREST CLUSTERS")
                        .size(10.0)
                        .color(palette.accent)
                        .strong(),
                );
                ui.add_space(4.0);
                if app.profile.clusters.is_empty() {
                    ui.label(
                        RichText::new("Not enough data yet — ask a few questions.")
                            .size(11.0)
                            .color(palette.text_dim),
                    );
                }
                for cluster in &app.profile.clusters {
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new(&cluster.label)
                                .size(11.5)
                                .color(palette.cold)
                                .strong(),
                        );
                        ui.label(
                            RichText::new(format!(
                                "{} requests • {:.0}%",
                                cluster.count,
                                cluster.share * 100.0
                            ))
                            .size(10.0)
                            .color(palette.text_dim),
                        );
                    });
                    ui.label(
                        RichText::new(cluster.keywords.join(" • "))
                            .size(10.0)
                            .color(palette.text_dim),
                    );
                    ui.add_space(4.0);
                }

                ui.add_space(8.0);
                ui.label(
                    RichText::new("YOUR NOTES")
                        .size(10.0)
                        .color(palette.accent)
                        .strong(),
                );
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    ui.add(
                        TextEdit::singleline(&mut app.note_input)
                            .hint_text("Example: my project is about robots, built with Rust…")
                            .desired_width(ui.available_width() - 70.0),
                    );
                    if ui
                        .add(
                            egui::Button::new("+")
                                .fill(palette.panel_raised)
                                .stroke(Stroke::new(1.0, palette.border)),
                        )
                        .clicked()
                    {
                        app.add_note();
                    }
                });
                for note in &app.profile.notes {
                    ui.label(RichText::new(format!("• {note}")).size(11.0).color(palette.text));
                }

                ui.add_space(10.0);
                ui.label(
                    RichText::new("REQUEST HISTORY")
                        .size(10.0)
                        .color(palette.accent)
                        .strong(),
                );
                ui.add_space(4.0);
                for request in app.profile.requests.iter().rev().take(40) {
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new(format_timestamp(request.at))
                                .size(9.5)
                                .color(palette.text_dim),
                        );
                        ui.label(
                            RichText::new(&request.intent)
                                .size(9.5)
                                .color(palette.cold),
                        );
                        ui.label(
                            RichText::new(&request.text)
                                .size(11.0)
                                .color(palette.text),
                        );
                    });
                }
            });
    });
}

/// The settings tab: everything about look, feel and system.
fn settings(ui: &mut egui::Ui, app: &mut UltronApp, palette: &UltronPalette) {
    let height = ui.available_height();
    let panel = panel_frame(ui, palette);

    panel.show(ui, |ui| {
        ui.set_min_height(height - 22.0);
        ui.label(
            RichText::new("SETTINGS")
                .size(13.0)
                .color(palette.accent_hot)
                .strong(),
        );
        ui.separator();

        ScrollArea::vertical()
            .id_salt("settings")
            .auto_shrink([false, false])
            .max_height(height - 90.0)
            .show(ui, |ui| {
                // --- Appearance -------------------------------------------------
                ui.label(RichText::new("APPEARANCE").size(10.0).color(palette.accent).strong());
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    ui.label(RichText::new("Reactor hue (°)").size(11.0).color(palette.text));
                    ui.add(
                        egui::Slider::new(&mut app.config.theme.accent_hue, 0.0..=360.0)
                            .text("hue")
                    );
                });
                ui.horizontal(|ui| {
                    ui.label(RichText::new("Glow intensity").size(11.0).color(palette.text));
                    ui.add(
                        egui::Slider::new(&mut app.config.theme.glow_intensity, 0.0..=1.0)
                            .text("glow")
                    );
                });
                ui.horizontal(|ui| {
                    ui.label(RichText::new("Grid density").size(11.0).color(palette.text));
                    ui.add(
                        egui::Slider::new(&mut app.config.theme.grid_density, 10.0..=120.0)
                            .text("px")
                    );
                });
                ui.horizontal(|ui| {
                    ui.label(RichText::new("Corner radius").size(11.0).color(palette.text));
                    ui.add(
                        egui::Slider::new(&mut app.config.theme.panel_radius, 0.0..=14.0)
                            .text("px")
                    );
                });
                ui.checkbox(
                    &mut app.config.theme.animated_core,
                    RichText::new("Animated reactor core").size(11.0),
                );
                ui.checkbox(
                    &mut app.config.theme.scanlines,
                    RichText::new("Scanline CRT").size(11.0),
                );
                ui.checkbox(
                    &mut app.config.theme.light_theme,
                    RichText::new("Light theme (steel daylight)").size(11.0),
                );
                ui.add_space(8.0);

                // --- Voice ------------------------------------------------------
                ui.label(RichText::new("VOICE").size(10.0).color(palette.accent).strong());
                ui.add_space(4.0);
                ui.checkbox(
                    &mut app.config.tts.enabled,
                    RichText::new("Ultron reads answers aloud").size(11.0),
                );
                ui.horizontal(|ui| {
                    ui.label(RichText::new("Speaking rate").size(11.0).color(palette.text));
                    ui.add(
                        egui::Slider::new(&mut app.config.tts.speed, 0.6..=1.6)
                            .text("x")
                    );
                });
                ui.horizontal(|ui| {
                    ui.label(RichText::new("Volume").size(11.0).color(palette.text));
                    ui.add(
                        egui::Slider::new(&mut app.config.tts.volume, 0.0..=1.0)
                            .text("vol")
                    );
                });
                ui.label(
                    RichText::new(format!("Available voices: {}", app.tts_voices().join(", ")))
                        .size(10.0)
                        .color(palette.text_dim),
                );
                ui.add_space(8.0);

                // --- Wake word --------------------------------------------------
                ui.label(RichText::new("WAKE WORD").size(10.0).color(palette.accent).strong());
                ui.add_space(4.0);
                ui.checkbox(
                    &mut app.config.wake.clap_to_wake,
                    RichText::new("Clap twice to open the app").size(11.0),
                );
                ui.checkbox(
                    &mut app.config.wake.background_listening,
                    RichText::new("Run hidden in the tray, keep listening for claps").size(11.0),
                );
                ui.checkbox(
                    &mut app.config.wake.start_minimized,
                    RichText::new("Start in hidden mode").size(11.0),
                );
                ui.horizontal(|ui| {
                    ui.label(RichText::new("Clap threshold").size(11.0).color(palette.text));
                    ui.add(
                        egui::Slider::new(&mut app.config.wake.clap_threshold, 0.05..=0.5)
                            .text("rms")
                    );
                });
                ui.horizontal(|ui| {
                    ui.label(RichText::new("Gap between claps").size(11.0).color(palette.text));
                    ui.add(
                        egui::Slider::new(&mut app.config.wake.clap_window_ms, 300..=2000)
                            .text("ms")
                    );
                });
                ui.add_space(8.0);

                // --- Search ------------------------------------------------------
                ui.label(RichText::new("SEARCH").size(10.0).color(palette.accent).strong());
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    ui.label(RichText::new("Results per query").size(11.0).color(palette.text));
                    ui.add(
                        egui::Slider::new(&mut app.config.search.max_results, 3..=20)
                            .text("n")
                    );
                });
                ui.horizontal(|ui| {
                    ui.label(RichText::new("Timeout").size(11.0).color(palette.text));
                    ui.add(
                        egui::Slider::new(&mut app.config.search.timeout_secs, 4..=40)
                            .text("s")
                    );
                });
                ui.checkbox(
                    &mut app.config.search.deep_research,
                    RichText::new("Enable deep research by default").size(11.0),
                );
                ui.add_space(8.0);

                // --- System ------------------------------------------------------
                ui.label(RichText::new("SYSTEM").size(10.0).color(palette.accent).strong());
                ui.add_space(4.0);
                ui.label(
                    RichText::new(format!(
                        "ASR: {}",
                        if app.asr_ready {
                            "ready (English Zipformer)"
                        } else {
                            "model not loaded"
                        }
                    ))
                    .size(10.5)
                    .color(if app.asr_ready { palette.text } else { palette.warn }),
                );
                ui.label(
                    RichText::new(format!(
                        "TTS: {}",
                        if app.tts_ready {
                            "ready (offline Piper VITS)"
                        } else {
                            "model not loaded"
                        }
                    ))
                    .size(10.5)
                    .color(if app.tts_ready { palette.text } else { palette.warn }),
                );
                ui.label(
                    RichText::new(format!("Config: {}", crate::config::Config::path().display()))
                        .size(10.0)
                        .color(palette.text_dim),
                );

                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    if ui
                        .add(
                            egui::Button::new("💾 SAVE SETTINGS")
                                .fill(palette.accent.gamma_multiply(0.30))
                                .stroke(Stroke::new(1.0, palette.accent)),
                        )
                        .clicked()
                    {
                        app.save_config();
                    }
                    if ui
                        .add(
                            egui::Button::new("🧪 RUN SELF-TEST")
                                .fill(palette.panel_raised)
                                .stroke(Stroke::new(1.0, palette.border)),
                        )
                        .clicked()
                    {
                        app.run_self_test();
                    }
                    if ui
                        .add(
                            egui::Button::new("🛑 QUIT")
                                .fill(palette.panel_raised)
                                .stroke(Stroke::new(1.0, palette.border)),
                        )
                        .clicked()
                    {
                        app.quit = true;
                    }
                });
            });
    });
}



