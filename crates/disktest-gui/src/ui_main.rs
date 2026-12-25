use disktest_core::{
    evaluate_pattern_selection, recommend_patterns_for_volume, DeviceProfile, LogLevel, TestState,
    ThemeMode, ALL_PROFILES, PATTERN_SEQUENCE,
};
use egui::{Color32, Context, ProgressBar, RichText, ScrollArea, Ui};

use crate::app::{ActiveDialog, DiskTestApp};

pub fn render_main_ui(app: &mut DiskTestApp, ctx: &Context) {
    // Menüleiste
    egui::TopBottomPanel::top("menu_bar").show(ctx, |ui| {
        egui::menu::bar(ui, |ui| {
            ui.menu_button("Datei", |ui| {
                if ui.button("Ordner auswählen...").clicked() {
                    if let Some(path) = rfd::FileDialog::new().pick_folder() {
                        app.target_path = path.to_string_lossy().to_string();
                        app.refresh_path_stats();
                    }
                    ui.close_menu();
                }
                if ui.button("Nach Sessions scannen").clicked() {
                    app.start_startup_scan(Some(ctx.clone()));
                    ui.close_menu();
                }
                if ui.button("Fake-Schnelltest (Probe)...").clicked() {
                    app.open_probe_dialog();
                    ui.close_menu();
                }
                ui.separator();
                if ui.button("Beenden (Ctrl+Q)").clicked() {
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                    ui.close_menu();
                }
            });

            ui.menu_button("Bearbeiten", |ui| {
                if ui.button("Log leeren (Ctrl+L)").clicked() {
                    app.logs.clear();
                    ui.close_menu();
                }
                ui.separator();
                ui.label("Farbschema:");
                if ui
                    .selectable_label(app.settings.theme == ThemeMode::System, "System")
                    .clicked()
                {
                    app.set_theme(ctx, ThemeMode::System);
                    ui.close_menu();
                }
                if ui
                    .selectable_label(app.settings.theme == ThemeMode::Light, "Hell")
                    .clicked()
                {
                    app.set_theme(ctx, ThemeMode::Light);
                    ui.close_menu();
                }
                if ui
                    .selectable_label(app.settings.theme == ThemeMode::Dark, "Dunkel")
                    .clicked()
                {
                    app.set_theme(ctx, ThemeMode::Dark);
                    ui.close_menu();
                }
            });

            ui.menu_button("Hilfe", |ui| {
                if ui.button("Über DiskTest").clicked() {
                    app.dialog = Some(ActiveDialog::About);
                    ui.close_menu();
                }
            });
        });
    });

    // Statusleiste
    egui::TopBottomPanel::bottom("status_bar").show(ctx, |ui| {
        ui.horizontal(|ui| {
            ui.label(&app.status_message);
            if app.scanning {
                ui.spinner();
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if !app.session_label.is_empty() {
                    ui.label(RichText::new(&app.session_label).small().weak());
                }
            });
        });
    });

    // Hauptinhalt
    egui::CentralPanel::default().show(ctx, |ui| {
        ui.spacing_mut().item_spacing.y = 10.0;

        render_config_section(app, ui);
        render_control_section(app, ui, ctx);
        render_progress_section(app, ui);
        render_log_section(app, ui);
    });
}

fn render_config_section(app: &mut DiskTestApp, ui: &mut Ui) {
    let is_idle = app.test_state == TestState::Idle;
    let can_edit_size =
        is_idle || (app.test_state == TestState::Paused && app.engine_control.is_none());
    let can_edit_path = is_idle && !app.resume_mode;
    let can_edit_file_size = is_idle && !app.resume_mode;
    let can_edit_patterns = is_idle || app.test_state == TestState::Paused;

    egui::Frame::group(ui.style()).show(ui, |ui| {
        ui.label(RichText::new("Konfiguration").strong());
        ui.add_space(4.0);

        // Zeile 1: Zielpfad
        ui.horizontal(|ui| {
            ui.label("Zielpfad:");
            let resp = ui.add_enabled(
                can_edit_path,
                egui::TextEdit::singleline(&mut app.target_path)
                    .hint_text("z.B. D:\\")
                    .desired_width(ui.available_width() - 210.0),
            );
            if resp.changed() {
                app.refresh_path_stats();
            }

            if ui
                .add_enabled(can_edit_path, egui::Button::new("Browse..."))
                .clicked()
            {
                if let Some(folder) = rfd::FileDialog::new()
                    .set_directory(&app.target_path)
                    .pick_folder()
                {
                    app.target_path = folder.to_string_lossy().to_string();
                    app.refresh_path_stats();
                }
            }

            ui.add_enabled_ui(can_edit_path, |ui| {
                egui::ComboBox::from_id_salt("drive_quick_select")
                    .selected_text("Laufwerk")
                    .width(90.0)
                    .show_ui(ui, |ui| {
                        let drives = app.available_drives.clone();
                        for drive in drives {
                            let s = drive.to_string_lossy().to_string();
                            if ui.selectable_label(app.target_path == s, &s).clicked() {
                                app.target_path = s;
                                app.refresh_path_stats();
                            }
                        }
                    });
            });
        });

        // Zeile 2: Testgröße-Slider
        ui.horizontal(|ui| {
            ui.label("Testgröße:");
            let max_gb = app.max_available_gb.max(1.0);
            ui.add_enabled(
                can_edit_size && !app.whole_drive,
                egui::Slider::new(&mut app.test_size_gb, 0.1..=max_gb)
                    .fixed_decimals(1)
                    .suffix(" GB"),
            );
        });

        // Zeile 3: Freier Speicher, Laufwerk-Badge, Profil, Ganzes Laufwerk, Dateigröße, Chunk, Logs
        ui.horizontal_wrapped(|ui| {
            ui.label(&app.free_space_label);
            let badge = app.volume_info.short_badge();
            if badge != "Unbekannt" {
                ui.label(
                    RichText::new(format!("[{badge}]"))
                        .small()
                        .color(if app.volume_info.is_fat32() {
                            Color32::from_rgb(253, 126, 20)
                        } else {
                            Color32::from_rgb(100, 160, 220)
                        }),
                )
                .on_hover_text(if app.volume_info.is_fat32() {
                    "FAT32 erkannt: Maximale Dateigröße ist auf 2048 MB begrenzt (4-GB-Dateisystemgrenze)."
                } else {
                    "Erkanntes Dateisystem / Bus / Medientyp"
                });
            }
            ui.separator();

            ui.label("Profil:");
            ui.add_enabled_ui(is_idle && !app.resume_mode, |ui| {
                egui::ComboBox::from_id_salt("device_profile_combo")
                    .selected_text(app.device_profile.display_name())
                    .width(175.0)
                    .show_ui(ui, |ui| {
                        for prof in ALL_PROFILES {
                            let label = if prof == DeviceProfile::Auto {
                                format!(
                                    "Auto ({})",
                                    app.volume_info.recommended_profile().as_code()
                                )
                            } else {
                                prof.display_name().to_string()
                            };
                            if ui
                                .selectable_label(app.device_profile == prof, label)
                                .clicked()
                            {
                                app.apply_profile(prof);
                            }
                        }
                    });
            });
            ui.separator();

            if ui
                .add_enabled(
                    can_edit_size,
                    egui::Checkbox::new(&mut app.whole_drive, "Ganzes Laufwerk"),
                )
                .changed()
                && app.whole_drive
            {
                app.test_size_gb = app.max_available_gb;
            }

            ui.separator();
            ui.label("Dateigröße:");
            let old_mb = app.file_size_mb;
            let max_mb = if app.volume_info.is_fat32() {
                2048
            } else {
                10240
            };
            ui.add_enabled(
                can_edit_file_size,
                egui::DragValue::new(&mut app.file_size_mb)
                    .range(128..=max_mb)
                    .speed(128.0)
                    .suffix(" MB"),
            );
            if app.file_size_mb != old_mb {
                // Auf 128 MB Schritte runden (Minimum 128 MB)
                let rounded = ((app.file_size_mb + 64) / 128).max(1) * 128;
                app.file_size_mb = rounded.clamp(128, max_mb);
                app.refresh_path_stats();
            }
            ui.label(format!("({:.2} GB)", app.file_size_mb as f64 / 1024.0));

            ui.separator();
            ui.label("Chunk:");
            ui.add_enabled_ui(is_idle && !app.resume_mode, |ui| {
                egui::ComboBox::from_id_salt("chunk_size_combo")
                    .selected_text(format!("{} MB", app.chunk_size_mb))
                    .width(72.0)
                    .show_ui(ui, |ui| {
                        for mb in [4usize, 8, 16, 32, 64] {
                            ui.selectable_value(&mut app.chunk_size_mb, mb, format!("{mb} MB"));
                        }
                    });
            });

            ui.separator();
            ui.add_enabled(
                is_idle,
                egui::Checkbox::new(&mut app.log_in_userdir, "Logs im Benutzerordner speichern"),
            )
            .on_hover_text(
                "Speichert Log-Dateien unter ~/DiskTest_Logs statt im Zielpfad.",
            );
        });

        ui.separator();

        // Testmuster-Auswahl
        ui.horizontal_wrapped(|ui| {
            ui.label(RichText::new("Testmuster:").strong());
            for pattern in PATTERN_SEQUENCE {
                let is_completed = app
                    .completed_patterns
                    .iter()
                    .any(|c| c.eq_ignore_ascii_case(pattern.as_code()));
                let mut checked = app.selected_patterns.contains(&pattern);
                let label = if is_completed {
                    RichText::new(format!("{} ✓", pattern.display_name()))
                        .color(Color32::from_rgb(40, 167, 69))
                        .strong()
                } else {
                    RichText::new(pattern.display_name())
                };

                let resp = ui.add_enabled(
                    can_edit_patterns,
                    egui::Checkbox::new(&mut checked, label),
                );
                if resp.changed() {
                    app.try_toggle_pattern(pattern, checked);
                }
            }

            if ui
                .add_enabled(can_edit_patterns, egui::Button::new("Alle auswählen"))
                .clicked()
            {
                app.patterns_manually_overridden = true;
                app.selected_patterns = PATTERN_SEQUENCE.into_iter().collect();
                app.push_pattern_update_if_paused();
            }
            if ui
                .add_enabled(can_edit_patterns, egui::Button::new("Alle abwählen"))
                .clicked()
            {
                app.try_deselect_all_patterns();
            }
        });

        // Empfehlungsbanner anhand des erkannten Laufwerkstyps
        if !app.target_path.is_empty() && is_idle && !app.resume_mode {
            let rec = recommend_patterns_for_volume(&app.volume_info);
            let rec_codes: Vec<&str> = rec.patterns.iter().map(|p| p.as_code()).collect();
            let current = app.ordered_selected_patterns();
            let advice = evaluate_pattern_selection(&app.volume_info, &current);

            ui.add_space(2.0);
            ui.horizontal_wrapped(|ui| {
                if let Some(hint) = advice {
                    ui.label(
                        RichText::new(format!(
                            "Erkannt: {} – Empfehlung: {} (aktuell abweichend)",
                            rec.drive_label,
                            rec_codes.join(", ")
                        ))
                        .small()
                        .color(Color32::from_rgb(253, 126, 20)),
                    )
                    .on_hover_text(hint);
                    if ui.small_button("Empfehlung übernehmen").clicked() {
                        app.apply_recommended_patterns();
                    }
                } else {
                    ui.label(
                        RichText::new(format!(
                            "Erkannt: {} – Empfohlenes Muster aktiv ({})",
                            rec.drive_label,
                            rec_codes.join(", ")
                        ))
                        .small()
                        .color(Color32::from_rgb(40, 167, 69)),
                    )
                    .on_hover_text(rec.reason);
                }
            });
        }
    });
}

fn render_control_section(app: &mut DiskTestApp, ui: &mut Ui, ctx: &Context) {
    let is_idle = app.test_state == TestState::Idle;
    let is_running = app.test_state == TestState::Running;
    let is_paused = app.test_state == TestState::Paused;

    egui::Frame::group(ui.style()).show(ui, |ui| {
        ui.label(RichText::new("Steuerung").strong());
        ui.add_space(4.0);

        ui.horizontal(|ui| {
            let start_label = if is_paused {
                "▶ Fortsetzen"
            } else {
                "▶ Start"
            };
            if ui
                .add_enabled(
                    is_idle || is_paused,
                    egui::Button::new(start_label).min_size(egui::vec2(120.0, 34.0)),
                )
                .clicked()
            {
                app.handle_start_or_resume(ctx);
            }

            if ui
                .add_enabled(
                    is_running,
                    egui::Button::new("⏸ Pause").min_size(egui::vec2(100.0, 34.0)),
                )
                .clicked()
            {
                app.handle_pause();
            }

            if ui
                .add_enabled(
                    is_running,
                    egui::Button::new("⏸ Pause nach Datei").min_size(egui::vec2(150.0, 34.0)),
                )
                .clicked()
            {
                app.handle_pause_after_file();
            }

            if ui
                .add_enabled(
                    is_running || is_paused,
                    egui::Button::new("⏹ Test Abbrechen").min_size(egui::vec2(140.0, 34.0)),
                )
                .clicked()
            {
                app.dialog = Some(ActiveDialog::StopConfirmation);
            }

            if ui
                .add_enabled(
                    is_idle,
                    egui::Button::new("🔍 Fake-Schnelltest").min_size(egui::vec2(145.0, 34.0)),
                )
                .on_hover_text("Prüft schnell auf Fake-Kapazitäten (Wrap-Around / Null-Seiten)")
                .clicked()
            {
                app.open_probe_dialog();
            }

            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let can_delete = is_idle && app.existing_files_count > 0;
                if ui
                    .add_enabled(
                        can_delete,
                        egui::Button::new("🗑 Dateien löschen").min_size(egui::vec2(140.0, 34.0)),
                    )
                    .clicked()
                {
                    app.handle_delete_files_request();
                }
            });
        });
    });
}

fn render_progress_section(app: &mut DiskTestApp, ui: &mut Ui) {
    egui::Frame::group(ui.style()).show(ui, |ui| {
        ui.label(RichText::new("Fortschritt").strong());
        ui.add_space(4.0);

        // Drei Fortschrittsbalken
        let bar_row = |ui: &mut Ui, label: &str, percent: f32| {
            ui.horizontal(|ui| {
                ui.add_sized([95.0, 18.0], egui::Label::new(label));
                let frac = (percent / 100.0).clamp(0.0, 1.0);
                ui.add(
                    ProgressBar::new(frac)
                        .show_percentage()
                        .desired_width(ui.available_width()),
                );
            });
        };

        bar_row(ui, "Test:", app.test_percent);
        bar_row(ui, "Alle Dateien:", app.phase_percent);
        bar_row(ui, "Datei:", app.file_percent);

        ui.horizontal(|ui| {
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.label(format!("Geschätzte Restzeit: {}", app.eta_text));
            });
        });

        ui.separator();

        // Detail-Grid
        egui::Grid::new("progress_details")
            .num_columns(4)
            .spacing([28.0, 6.0])
            .show(ui, |ui| {
                ui.label(RichText::new("Muster:").strong());
                ui.label(&app.pattern_text);
                ui.label(RichText::new("Phase:").strong());
                ui.label(&app.phase_text);
                ui.end_row();

                ui.label(RichText::new("Datei:").strong());
                ui.label(&app.file_text);
                ui.label(RichText::new("Geschw.:").strong());
                ui.label(&app.speed_text);
                ui.end_row();
            });

        if let Some(snap) = app.health_end.as_ref().or(app.health_start.as_ref()) {
            ui.add_space(4.0);
            ui.label(
                RichText::new(format!("Health: {}", snap.summary_line()))
                    .small()
                    .weak(),
            );
        }

        ui.add_space(6.0);

        // Klickbarer Fehler-Counter
        let err_count = app.errors.len();
        let bg = if err_count == 0 {
            Color32::from_rgb(40, 167, 69)
        } else {
            Color32::from_rgb(220, 53, 69)
        };
        let text = if err_count == 0 {
            "Fehler: 0".to_string()
        } else {
            format!("Fehler: {err_count} (klicken für Details)")
        };

        let btn = egui::Button::new(RichText::new(text).color(Color32::WHITE).strong().size(15.0))
            .fill(bg)
            .min_size(egui::vec2(ui.available_width(), 34.0));
        let resp = ui.add(btn);
        if resp.clicked() && err_count > 0 {
            app.dialog = Some(ActiveDialog::ErrorDetail);
        }
    });
}

fn render_log_section(app: &mut DiskTestApp, ui: &mut Ui) {
    let available_h = ui.available_height().max(120.0);
    egui::Frame::group(ui.style()).show(ui, |ui| {
        ui.horizontal(|ui| {
            ui.label(RichText::new("Log").strong());
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.small_button("Leeren").clicked() {
                    app.logs.clear();
                }
                ui.checkbox(&mut app.log_auto_scroll, "Auto-Scroll");
            });
        });
        ui.add_space(4.0);

        let is_dark = ui.visuals().dark_mode;
        ScrollArea::vertical()
            .id_salt("log_scroll")
            .max_height((available_h - 36.0).max(80.0))
            .auto_shrink([false, false])
            .stick_to_bottom(app.log_auto_scroll)
            .show(ui, |ui| {
                for entry in &app.logs {
                    let color = match entry.level {
                        LogLevel::Info => {
                            if is_dark {
                                Color32::from_rgb(224, 224, 224)
                            } else {
                                Color32::from_rgb(20, 20, 20)
                            }
                        }
                        LogLevel::Success => Color32::from_rgb(40, 167, 69),
                        LogLevel::Warning => Color32::from_rgb(253, 126, 20),
                        LogLevel::Error => Color32::from_rgb(220, 53, 69),
                    };
                    ui.label(RichText::new(entry.format_line()).monospace().color(color));
                }
            });
    });
}
