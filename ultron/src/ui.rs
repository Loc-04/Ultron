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
            if ui.button("✕").on_hover_text("Đóng (Ultron vẫn chạy ngầm)").clicked() {
                app.request_close();
            }
            if ui.button("—").on_hover_text("Thu nhỏ").clicked() {
                app.minimize();
            }
            ui.label(
                RichText::new(crate::GREETING)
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
                "ĐANG LẮNG NGHE — vỗ tay 2 lần để gọi"
            } else {
                "Ẩn trong tray — vỗ tay 2 lần để mở"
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
            (Tab::Console, "🖥  CORE", "Tra cứu nhanh, có trích dẫn"),
            (Tab::Research, "🔬  DEEP RESEARCH", "Báo cáo nhiều vòng, đa nguồn"),
            (Tab::Analysis, "🧠  NEED ANALYSIS", "Ultron hiểu ngài cần gì"),
            (Tab::Settings, "⚙  SETTINGS", "Giao diện, giọng nói, hệ thống"),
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
            RichText::new(format!("Câu hỏi: {}", app.profile.total))
                .size(10.0)
                .color(palette.text_dim),
        );
        ui.label(
            RichText::new(format!("Tìm kiếm: {}", app.search_log.len()))
                .size(10.0)
                .color(palette.text_dim),
        );
        ui.label(
            RichText::new(format!("Trích dẫn: {}", app.total_citations()))
                .size(10.0)
                .color(palette.text_dim),
        );

        ui.add_space(8.0);
        if ui
            .add(
                egui::Button::new("🔊  THỬ GIỌNG NÓI")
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
                    RichText::new("⟳ đang tìm…")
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
                    .on_hover_text("Xóa hội thoại")
                    .clicked()
                {
                    app.clear_conversation();
                }
                if ui
                    .add(egui::Button::new("🎤"))
                    .on_hover_text("Nhập bằng giọng nói")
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
                            RichText::new(crate::GREETING)
                                .size(14.0)
                                .color(palette.text)
                                .italics(),
                        );
                        ui.label(
                            RichText::new(
                                "Hỏi tôi bất cứ điều gì. Tôi tìm kiếm độc lập, không cần API key.",
                            )
                            .size(11.0)
                            .color(palette.text_dim),
                        );
                    });
                }

                for message in app.messages.clone() {
                    draw_message(ui, app, palette, &message);
                }
            });

        ui.separator();

        // Input row.
        ui.horizontal(|ui| {
            let response = ui.add(
                TextEdit::singleline(&mut app.input)
                    .hint_text("Đặt câu hỏi cho Ultron…  (Enter để gửi)")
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
                    .on_hover_text("Dừng nghe")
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
                .on_hover_text("Nói bằng tiếng Việt hoặc tiếng Anh")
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
                .on_hover_text("Deep research (nhiều vòng, đa nguồn)")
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

/// Draw a single conversation message.
fn draw_message(
    ui: &mut egui::Ui,
    app: &UltronApp,
    palette: &UltronPalette,
    message: &crate::app::Message,
) {
    ui.add_space(6.0);
    let (role_text, role_color) = match message.role {
        crate::app::Role::User => ("NGƯỜI DÙNG", palette.cold),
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
                RichText::new("fan-out đa truy vấn → thu thập → chấm điểm → báo cáo có trích dẫn")
                    .size(10.0)
                    .color(palette.text_dim),
            );
        });
        ui.separator();

        ui.horizontal(|ui| {
            ui.add(
                TextEdit::singleline(&mut app.research_input)
                    .hint_text("Câu hỏi cần nghiên cứu sâu…")
                    .desired_width(ui.available_width() - 130.0),
            );
            if ui
                .add(
                    egui::Button::new("🔬 NGHIÊN CỨU")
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
            ui.label(RichText::new("Vòng:").size(10.0).color(palette.text_dim));
            ui.add(
                egui::Slider::new(&mut app.config.search.deep_rounds, 1..=4)
                    .text("rounds")
            );
            ui.label(RichText::new("Song song:").size(10.0).color(palette.text_dim));
            ui.add(
                egui::Slider::new(&mut app.config.search.deep_parallelism, 1..=6)
                    .text("parallel")
            );
            if ui
                .add(
                    egui::Button::new("⚙ NHẬT KÝ")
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
                        RichText::new(format!("Câu hỏi: {}", report.question))
                            .size(13.0)
                            .color(palette.accent_hot)
                            .strong(),
                    );
                    ui.label(
                        RichText::new(format!(
                            "{} vòng • {} truy vấn phụ • {} nguồn • {} ms",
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
                        RichText::new("NGUỒN ĐÃ DÙNG")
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
                            RichText::new("Chưa có báo cáo nào.")
                                .size(13.0)
                                .color(palette.text_dim),
                        );
                        ui.label(
                            RichText::new(
                                "Deep research sẽ tự mở rộng câu hỏi thành nhiều truy vấn con, \
                                 tìm trên nhiều nguồn, chấm điểm và viết báo cáo kèm trích dẫn.",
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
                RichText::new("Ultron tự học nhu cầu của ngài — hoàn toàn cục bộ")
                    .size(10.0)
                    .color(palette.text_dim),
            );
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui
                    .add(egui::Button::new("🗑"))
                    .on_hover_text("Xóa hồ sơ")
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
                    RichText::new(&app.profile.summary(&app.config.search.language))
                        .size(12.0)
                        .color(palette.text),
                );
                ui.add_space(10.0);

                ui.label(
                    RichText::new("NHÓM NHU CẦU")
                        .size(10.0)
                        .color(palette.accent)
                        .strong(),
                );
                ui.add_space(4.0);
                if app.profile.clusters.is_empty() {
                    ui.label(
                        RichText::new("Chưa đủ dữ liệu — hãy đặt vài câu hỏi.")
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
                                "{} yêu cầu • {:.0}%",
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
                    RichText::new("GHI CHÚ CỦA NGÀI")
                        .size(10.0)
                        .color(palette.accent)
                        .strong(),
                );
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    ui.add(
                        TextEdit::singleline(&mut app.note_input)
                            .hint_text("Ví dụ: dự án của tôi về robot, làm việc với Rust…")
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
                    RichText::new("LỊCH SỬ YÊU CẦU")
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
                ui.label(RichText::new("GIAO DIỆN").size(10.0).color(palette.accent).strong());
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    ui.label(RichText::new("Màu reactor (°)").size(11.0).color(palette.text));
                    ui.add(
                        egui::Slider::new(&mut app.config.theme.accent_hue, 0.0..=360.0)
                            .text("hue")
                    );
                });
                ui.horizontal(|ui| {
                    ui.label(RichText::new("Độ phát sáng").size(11.0).color(palette.text));
                    ui.add(
                        egui::Slider::new(&mut app.config.theme.glow_intensity, 0.0..=1.0)
                            .text("glow")
                    );
                });
                ui.horizontal(|ui| {
                    ui.label(RichText::new("Mật độ lưới").size(11.0).color(palette.text));
                    ui.add(
                        egui::Slider::new(&mut app.config.theme.grid_density, 10.0..=120.0)
                            .text("px")
                    );
                });
                ui.horizontal(|ui| {
                    ui.label(RichText::new("Bo góc").size(11.0).color(palette.text));
                    ui.add(
                        egui::Slider::new(&mut app.config.theme.panel_radius, 0.0..=14.0)
                            .text("px")
                    );
                });
                ui.checkbox(
                    &mut app.config.theme.animated_core,
                    RichText::new("Reactor core động").size(11.0),
                );
                ui.checkbox(
                    &mut app.config.theme.scanlines,
                    RichText::new("Scanline CRT").size(11.0),
                );
                ui.checkbox(
                    &mut app.config.theme.light_theme,
                    RichText::new("Nền sáng (steel daylight)").size(11.0),
                );
                ui.add_space(8.0);

                // --- Voice ------------------------------------------------------
                ui.label(RichText::new("GIỌNG NÓI").size(10.0).color(palette.accent).strong());
                ui.add_space(4.0);
                ui.checkbox(
                    &mut app.config.tts.enabled,
                    RichText::new("Ultron đọc câu trả lời").size(11.0),
                );
                ui.horizontal(|ui| {
                    ui.label(RichText::new("Tốc độ nói").size(11.0).color(palette.text));
                    ui.add(
                        egui::Slider::new(&mut app.config.tts.speed, 0.6..=1.6)
                            .text("x")
                    );
                });
                ui.horizontal(|ui| {
                    ui.label(RichText::new("Âm lượng").size(11.0).color(palette.text));
                    ui.add(
                        egui::Slider::new(&mut app.config.tts.volume, 0.0..=1.0)
                            .text("vol")
                    );
                });
                ui.label(
                    RichText::new(format!(
                        "Giọng khả dụng: {:?}",
                        app.tts_voices()
                    ))
                    .size(10.0)
                    .color(palette.text_dim),
                );
                ui.add_space(8.0);

                // --- Wake word --------------------------------------------------
                ui.label(RichText::new("TỪ ĐÁNH THỨC").size(10.0).color(palette.accent).strong());
                ui.add_space(4.0);
                ui.checkbox(
                    &mut app.config.wake.clap_to_wake,
                    RichText::new("Vỗ tay 2 lần để mở ứng dụng").size(11.0),
                );
                ui.checkbox(
                    &mut app.config.wake.background_listening,
                    RichText::new("Chạy ngầm trong tray, tiếp tục nghe vỗ tay").size(11.0),
                );
                ui.checkbox(
                    &mut app.config.wake.start_minimized,
                    RichText::new("Khởi động ở chế độ ẩn").size(11.0),
                );
                ui.horizontal(|ui| {
                    ui.label(RichText::new("Ngưỡng vỗ tay").size(11.0).color(palette.text));
                    ui.add(
                        egui::Slider::new(&mut app.config.wake.clap_threshold, 0.05..=0.5)
                            .text("rms")
                    );
                });
                ui.horizontal(|ui| {
                    ui.label(RichText::new("Khoảng cách 2 tiếng").size(11.0).color(palette.text));
                    ui.add(
                        egui::Slider::new(&mut app.config.wake.clap_window_ms, 300..=2000)
                            .text("ms")
                    );
                });
                ui.add_space(8.0);

                // --- Search ------------------------------------------------------
                ui.label(RichText::new("TÌM KIẾM").size(10.0).color(palette.accent).strong());
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    ui.label(RichText::new("Ngôn ngữ").size(11.0).color(palette.text));
                    ui.horizontal(|ui| {
                        if ui.selectable_label(
                            app.config.search.language == "vi",
                            RichText::new("Tiếng Việt").size(11.0),
                        )
                        .clicked()
                        {
                            app.config.search.language = "vi".into();
                        }
                        if ui.selectable_label(
                            app.config.search.language == "en",
                            RichText::new("English").size(11.0),
                        )
                        .clicked()
                        {
                            app.config.search.language = "en".into();
                        }
                    });
                });
                ui.horizontal(|ui| {
                    ui.label(RichText::new("Số kết quả").size(11.0).color(palette.text));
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
                    RichText::new("Bật deep research mặc định").size(11.0),
                );
                ui.add_space(8.0);

                // --- System ------------------------------------------------------
                ui.label(RichText::new("HỆ THỐNG").size(10.0).color(palette.accent).strong());
                ui.add_space(4.0);
                ui.label(
                    RichText::new(format!(
                        "ASR: {}",
                        if app.asr_ready {
                            "sẵn sàng (Zipformer đa ngôn ngữ)"
                        } else {
                            "chưa nạp model"
                        }
                    ))
                    .size(10.5)
                    .color(if app.asr_ready { palette.text } else { palette.warn }),
                );
                ui.label(
                    RichText::new(format!(
                        "TTS: {}",
                        if app.tts_ready {
                            "sẵn sàng (Piper VITS offline)"
                        } else {
                            "chưa nạp model"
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
                            egui::Button::new("💾 LƯU CÀI ĐẶT")
                                .fill(palette.accent.gamma_multiply(0.30))
                                .stroke(Stroke::new(1.0, palette.accent)),
                        )
                        .clicked()
                    {
                        app.save_config();
                    }
                    if ui
                        .add(
                            egui::Button::new("🧪 CHẠY TỰ KIỂM TRA")
                                .fill(palette.panel_raised)
                                .stroke(Stroke::new(1.0, palette.border)),
                        )
                        .clicked()
                    {
                        app.run_self_test();
                    }
                    if ui
                        .add(
                            egui::Button::new("🛑 THOÁT")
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



