use std::path::Path;

use disktest_core::{
    format_bytes, format_duration, get_disk_space, get_volume_info, recommend_patterns_for_volume,
    PatternType, ScannedSession, SessionManager, VolumeInfo,
};
use egui::{Color32, Context, ProgressBar, RichText, ScrollArea};

use crate::app::{ActiveDialog, DiskTestApp};

pub fn render_active_dialog(app: &mut DiskTestApp, ctx: &Context) {
    let Some(dialog) = app.dialog.clone() else {
        return;
    };

    let mut next_dialog: Option<ActiveDialog> = Some(dialog.clone());
    let mut action_after: Option<PostDialogAction> = None;

    match dialog {
        ActiveDialog::Probe(mut state) => {
            egui::Window::new("Fake-Kapazitäts-Schnelltest")
                .collapsible(false)
                .resizable(false)
                .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
                .default_width(480.0)
                .show(ctx, |ui| {
                    ui.label(
                        "Schreibt eindeutig markierte Stichproben-Blöcke und prüft nach Cache-Flush\n\
                         auf Wrap-Around oder Null-Seiten (analog zu f3probe).",
                    );
                    ui.add_space(8.0);
                    let max_gb = app.max_available_gb.max(0.1);
                    ui.add_enabled(
                        !state.running,
                        egui::Slider::new(&mut state.size_gb, 0.05..=max_gb)
                            .fixed_decimals(2)
                            .suffix(" GB"),
                    );

                    if state.running {
                        ui.add_space(6.0);
                        ui.label(format!("{} | {}", state.phase, state.speed_text));
                        ui.add(
                            ProgressBar::new((state.percent / 100.0).clamp(0.0, 1.0))
                                .show_percentage(),
                        );
                    }

                    if let Some(ref err) = state.error {
                        ui.add_space(6.0);
                        ui.label(RichText::new(err).color(Color32::from_rgb(220, 53, 69)));
                    }

                    if let Some(ref res) = state.result {
                        ui.add_space(8.0);
                        let color = if res.suspected_fake || res.corrupted_blocks > 0 {
                            Color32::from_rgb(220, 53, 69)
                        } else {
                            Color32::from_rgb(40, 167, 69)
                        };
                        let headline = if res.suspected_fake {
                            "VERDACHT AUF FAKE-KAPAZITÄT!"
                        } else if res.cancelled {
                            "Abgebrochen"
                        } else if res.corrupted_blocks > 0 {
                            "Fehler gefunden"
                        } else {
                            "OK – keine Anzeichen für Fake-Kapazität"
                        };
                        ui.label(RichText::new(headline).strong().color(color));
                        ui.label(format!(
                            "Geprüft: {} | OK: {} | Null: {} | Wrap: {} | Fehler: {} | Dauer: {}",
                            format_bytes(res.bytes_tested),
                            res.ok_blocks,
                            res.zeroed_blocks,
                            res.wrapped_blocks,
                            res.corrupted_blocks,
                            format_duration(res.elapsed_seconds)
                        ));
                        if let Some(real) = res.estimated_real_bytes {
                            ui.label(format!(
                                "Geschätzte echte Kapazität: ~{}",
                                format_bytes(real)
                            ));
                        }
                    }

                    ui.add_space(10.0);
                    let mut keep = true;
                    ui.horizontal(|ui| {
                        if !state.running {
                            if ui.button("Starten").clicked() {
                                action_after = Some(PostDialogAction::StartProbe(state.size_gb));
                            }
                            if ui.button("Schließen").clicked() {
                                keep = false;
                            }
                        } else if ui.button("Abbrechen").clicked() {
                            action_after = Some(PostDialogAction::CancelProbe);
                        }
                    });

                    next_dialog = if keep {
                        Some(ActiveDialog::Probe(state))
                    } else {
                        None
                    };
                });
        }

        ActiveDialog::DriveSelection {
            drives,
            mut selected,
            mut selected_volume,
            mut cached_selected,
        } => {
            if selected != cached_selected {
                selected_volume = if !selected.is_empty() && Path::new(&selected).exists() {
                    get_volume_info(Path::new(&selected))
                } else {
                    VolumeInfo::unknown()
                };
                cached_selected = selected.clone();
            }
            egui::Window::new("Laufwerk auswählen")
                .collapsible(false)
                .resizable(false)
                .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
                .default_width(460.0)
                .show(ctx, |ui| {
                    ui.label(
                        "Wählen Sie ein Laufwerk für den Test aus.\n\
                         Das Programm sucht automatisch nach vorhandenen Testdateien.",
                    );
                    ui.add_space(10.0);

                    ui.horizontal(|ui| {
                        ui.label("Laufwerk:");
                        egui::ComboBox::from_id_salt("dialog_drive_combo")
                            .selected_text(if selected.is_empty() {
                                "(Bitte wählen)"
                            } else {
                                &selected
                            })
                            .width(220.0)
                            .show_ui(ui, |ui| {
                                for d in &drives {
                                    let s = d.to_string_lossy().to_string();
                                    ui.selectable_value(&mut selected, s.clone(), s);
                                }
                            });
                        if ui.button("Durchsuchen...").clicked() {
                            if let Some(folder) = rfd::FileDialog::new().pick_folder() {
                                selected = folder.to_string_lossy().to_string();
                            }
                        }
                    });

                    if !selected.is_empty() {
                        if let Ok(space) = get_disk_space(Path::new(&selected)) {
                            ui.label(
                                RichText::new(format!(
                                    "Freier Speicher: {} von {}",
                                    format_bytes(space.free_bytes),
                                    format_bytes(space.total_bytes)
                                ))
                                .italics(),
                            );
                        }
                        let rec = recommend_patterns_for_volume(&selected_volume);
                        let rec_codes: Vec<&str> =
                            rec.patterns.iter().map(|p| p.as_code()).collect();
                        ui.label(
                            RichText::new(format!(
                                "Typ: {} | Empf. Muster: {}",
                                rec.drive_label,
                                rec_codes.join(", ")
                            ))
                            .small()
                            .color(Color32::from_rgb(100, 160, 220)),
                        );
                    }

                    ui.add_space(12.0);
                    let mut changed_keep = true;
                    ui.horizontal(|ui| {
                        if ui.button("OK").clicked()
                            && !selected.is_empty()
                            && Path::new(&selected).exists()
                        {
                            action_after = Some(PostDialogAction::SelectDrive(selected.clone()));
                            changed_keep = false;
                        }
                        if ui.button("Abbrechen").clicked() {
                            changed_keep = false;
                        }
                    });

                    if changed_keep {
                        next_dialog = Some(ActiveDialog::DriveSelection {
                            drives,
                            selected,
                            selected_volume,
                            cached_selected,
                        });
                    } else {
                        next_dialog = None;
                    }
                });
        }

        ActiveDialog::PatternSuggestionConfirm {
            recommendation,
            advice,
            current_patterns,
        } => {
            let current_codes: Vec<&str> = current_patterns.iter().map(|p| p.as_code()).collect();
            let rec_codes: Vec<&str> = recommendation.patterns.iter().map(|p| p.as_code()).collect();
            let rec_chunk_mb = (recommendation.chunk_size_bytes / (1024 * 1024)).max(1);

            egui::Window::new("Muster-Empfehlung für erkanntes Laufwerk")
                .collapsible(false)
                .resizable(false)
                .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
                .default_width(500.0)
                .show(ctx, |ui| {
                    ui.label(
                        RichText::new(format!(
                            "Erkanntes Laufwerk: {}",
                            recommendation.drive_label
                        ))
                        .strong(),
                    );
                    ui.add_space(6.0);
                    egui::Frame::group(ui.style()).show(ui, |ui| {
                        egui::Grid::new("pattern_suggest_grid")
                            .num_columns(2)
                            .spacing([16.0, 4.0])
                            .show(ui, |ui| {
                                ui.label(RichText::new("Aktuelle Auswahl:").strong());
                                ui.label(current_codes.join(", "));
                                ui.end_row();

                                ui.label(RichText::new("Empfohlene Muster:").strong());
                                ui.label(
                                    RichText::new(format!(
                                        "{} (Chunk: {rec_chunk_mb} MB)",
                                        rec_codes.join(", ")
                                    ))
                                    .color(Color32::from_rgb(40, 167, 69))
                                    .strong(),
                                );
                                ui.end_row();
                            });
                    });
                    ui.add_space(6.0);
                    ui.label(RichText::new(&advice).color(Color32::from_rgb(253, 126, 20)));
                    ui.add_space(10.0);
                    ui.horizontal(|ui| {
                        if ui.button("Empfehlung übernehmen & starten").clicked() {
                            action_after = Some(PostDialogAction::AcceptRecommendedAndStart);
                            next_dialog = None;
                        }
                        if ui.button("Mit aktueller Auswahl starten").clicked() {
                            action_after = Some(PostDialogAction::LaunchNewTestDirect);
                            next_dialog = None;
                        }
                        if ui.button("Abbrechen").clicked() {
                            next_dialog = None;
                        }
                    });
                });
        }

        ActiveDialog::MultiSessionSelection {
            sessions,
            mut selected_index,
            mut new_drive,
        } => {
            egui::Window::new("Mehrere Sessions gefunden")
                .collapsible(false)
                .resizable(true)
                .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
                .default_width(580.0)
                .show(ctx, |ui| {
                    ui.label(format!(
                        "Es wurden {} Session(s) oder Testdateien gefunden.",
                        sessions.len()
                    ));
                    ui.add_space(8.0);

                    ScrollArea::vertical().max_height(260.0).show(ui, |ui| {
                        for (idx, s) in sessions.iter().enumerate() {
                            let is_sel = !new_drive && selected_index == idx;
                            ui.horizontal(|ui| {
                                if ui.radio(is_sel, "").clicked() {
                                    selected_index = idx;
                                    new_drive = false;
                                }
                                ui.vertical(|ui| match s {
                                    ScannedSession::ActiveSession {
                                        path,
                                        progress_percent,
                                        pattern_name,
                                        error_count,
                                        file_count,
                                        last_modified,
                                    } => {
                                        ui.label(
                                            RichText::new(path.to_string_lossy()).strong(),
                                        );
                                        ui.label(format!(
                                            "Session: {progress_percent:.1}% | Muster: {pattern_name} | Dateien: {file_count} | Fehler: {error_count}"
                                        ));
                                        if let Some(m) = last_modified {
                                            ui.label(RichText::new(format!("Geändert: {m}")).small().weak());
                                        }
                                    }
                                    ScannedSession::OrphanedFiles {
                                        path,
                                        file_count,
                                        detected_pattern,
                                        total_size_gb,
                                        last_modified,
                                    } => {
                                        ui.label(
                                            RichText::new(path.to_string_lossy()).strong(),
                                        );
                                        ui.label(format!(
                                            "Verwaiste Dateien: {file_count} (~{total_size_gb:.1} GB) | Muster: {}",
                                            detected_pattern.as_deref().unwrap_or("unbekannt")
                                        ));
                                        if let Some(m) = last_modified {
                                            ui.label(RichText::new(format!("Geändert: {m}")).small().weak());
                                        }
                                    }
                                });
                            });
                            ui.separator();
                        }

                        if ui.radio(new_drive, "Neues Laufwerk wählen...").clicked() {
                            new_drive = true;
                        }
                    });

                    ui.add_space(10.0);
                    let mut keep = true;
                    ui.horizontal(|ui| {
                        if ui.button("Fortsetzen").clicked() {
                            if new_drive {
                                action_after = Some(PostDialogAction::OpenDriveSelection);
                            } else if let Some(sel) = sessions.get(selected_index) {
                                action_after = Some(PostDialogAction::OpenSession(sel.clone()));
                            }
                            keep = false;
                        }
                        if ui.button("Abbrechen").clicked() {
                            keep = false;
                        }
                    });

                    next_dialog = if keep {
                        Some(ActiveDialog::MultiSessionSelection {
                            sessions,
                            selected_index,
                            new_drive,
                        })
                    } else {
                        None
                    };
                });
        }

        ActiveDialog::SessionRestore { session } => {
            egui::Window::new("Vorherige Session gefunden")
                .collapsible(false)
                .resizable(false)
                .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
                .default_width(460.0)
                .show(ctx, |ui| {
                    ui.label("Eine vorherige Test-Session wurde gefunden:");
                    ui.add_space(8.0);
                    egui::Frame::group(ui.style()).show(ui, |ui| {
                        egui::Grid::new("restore_grid").num_columns(2).show(ui, |ui| {
                            ui.label(RichText::new("Zielpfad:").strong());
                            ui.label(&session.target_path);
                            ui.end_row();

                            ui.label(RichText::new("Fortschritt:").strong());
                            ui.label(format!("{:.1}%", session.get_progress_percentage()));
                            ui.end_row();

                            ui.label(RichText::new("Muster:").strong());
                            let pat = PatternType::from_code(&session.current_pattern_name)
                                .map(|p| p.display_name().to_string())
                                .unwrap_or_else(|| session.current_pattern_name.clone());
                            ui.label(pat);
                            ui.end_row();

                            ui.label(RichText::new("Fehler:").strong());
                            ui.label(session.errors.len().to_string());
                            ui.end_row();
                        });
                    });
                    ui.add_space(10.0);
                    ui.horizontal(|ui| {
                        if ui.button("Fortsetzen").clicked() {
                            action_after = Some(PostDialogAction::ResumeSession(session.clone()));
                            next_dialog = None;
                        }
                        if ui.button("Neuer Test").clicked() {
                            action_after =
                                Some(PostDialogAction::DeleteSessionFile(session.target_path.clone()));
                            next_dialog = None;
                        }
                        if ui.button("Abbrechen").clicked() {
                            next_dialog = None;
                        }
                    });
                });
        }

        ActiveDialog::FileRecovery(mut info) => {
            egui::Window::new("Testdateien gefunden")
                .collapsible(false)
                .resizable(false)
                .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
                .default_width(500.0)
                .show(ctx, |ui| {
                    ui.label(
                        "Es wurden Testdateien ohne passende Session gefunden.\n\
                         Wie möchten Sie fortfahren?",
                    );
                    ui.add_space(8.0);
                    egui::Frame::group(ui.style()).show(ui, |ui| {
                        egui::Grid::new("recovery_grid").num_columns(2).show(ui, |ui| {
                            ui.label(RichText::new("Gefunden:").strong());
                            ui.label(format!("{} Dateien", info.file_count));
                            ui.end_row();

                            ui.label(RichText::new("Vollständig:").strong());
                            ui.label(format!("{} Dateien", info.complete_count));
                            ui.end_row();

                            if info.smaller_consistent_count > 0 {
                                ui.label(RichText::new("Zu klein:").strong());
                                ui.label(format!("{} Dateien", info.smaller_consistent_count));
                                ui.end_row();
                            }

                            if info.corrupted_count > 0 {
                                ui.label(RichText::new("Beschädigt:").strong());
                                ui.label(format!("{} Dateien", info.corrupted_count));
                                ui.end_row();
                            }

                            ui.label(RichText::new("Gesamtgröße:").strong());
                            ui.label(format!("{:.1} GB", info.total_size_gb));
                            ui.end_row();

                            if let Some(ref pat) = info.detected_pattern {
                                ui.label(RichText::new("Muster:").strong());
                                ui.label(pat);
                                ui.end_row();
                            }
                        });
                    });

                    if info.corrupted_count > 0 {
                        ui.checkbox(
                            &mut info.overwrite_corrupted,
                            format!(
                                "Beschädigte Dateien überschreiben ({} Dateien)",
                                info.corrupted_count
                            ),
                        );
                    }
                    if info.smaller_consistent_count > 0 {
                        ui.checkbox(
                            &mut info.expand_smaller,
                            format!(
                                "Zu kleine Dateien auf {} MB vergrößern ({} Dateien)",
                                info.expected_size_mb, info.smaller_consistent_count
                            ),
                        );
                    }

                    ui.add_space(10.0);
                    let mut keep = true;
                    ui.horizontal(|ui| {
                        if ui.button("Test fortsetzen").clicked() {
                            action_after = Some(PostDialogAction::ContinueRecovery(info.clone()));
                            keep = false;
                        }
                        if ui.button("Neuer Test").clicked() {
                            if info.start_after_recovery {
                                action_after = Some(PostDialogAction::ForceStartNewTest);
                            }
                            keep = false;
                        }
                        if ui.button("Abbrechen").clicked() {
                            keep = false;
                        }
                    });
                    next_dialog = if keep {
                        Some(ActiveDialog::FileRecovery(info))
                    } else {
                        None
                    };
                });
        }

        ActiveDialog::FileExpansion {
            filename,
            current_file,
            total_files,
            file_percent,
            done,
            success_count,
            error_count,
            pending_target,
            pending_file_size,
            pending_overwrite,
        } => {
            egui::Window::new("Dateien werden vergrößert")
                .collapsible(false)
                .resizable(false)
                .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
                .default_width(480.0)
                .show(ctx, |ui| {
                    if done {
                        ui.label(format!(
                            "Abgeschlossen: {success_count} erfolgreich, {error_count} Fehler"
                        ));
                    } else {
                        ui.label(format!("Datei {current_file}/{total_files}: {filename}"));
                    }
                    ui.add_space(6.0);
                    ui.add(ProgressBar::new((file_percent / 100.0).clamp(0.0, 1.0)).show_percentage());
                    let overall = if total_files > 0 {
                        current_file as f32 / total_files as f32
                    } else {
                        1.0
                    };
                    ui.add(
                        ProgressBar::new(overall.clamp(0.0, 1.0))
                            .text(format!("Dateien: {current_file}/{total_files}")),
                    );
                    ui.add_space(8.0);
                    if ui.add_enabled(done, egui::Button::new("Weiter")).clicked() {
                        action_after = Some(PostDialogAction::FinishRecoveryAfterExpand {
                            target: pending_target,
                            file_size: pending_file_size,
                            overwrite: pending_overwrite,
                        });
                        next_dialog = None;
                    }
                });
        }

        ActiveDialog::DeleteFiles {
            target_path,
            file_count,
            total_size_bytes,
        } => {
            egui::Window::new("Testdateien löschen")
                .collapsible(false)
                .resizable(false)
                .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
                .default_width(420.0)
                .show(ctx, |ui| {
                    ui.label(RichText::new("Möchten Sie alle Testdateien löschen?").strong());
                    ui.add_space(6.0);
                    ui.label(format!("Pfad: {}", target_path.display()));
                    ui.label(format!("Anzahl: {file_count} Dateien"));
                    ui.label(format!("Größe: {}", format_bytes(total_size_bytes)));
                    ui.add_space(10.0);
                    ui.horizontal(|ui| {
                        if ui
                            .button(RichText::new("Löschen").color(Color32::from_rgb(220, 53, 69)))
                            .clicked()
                        {
                            action_after = Some(PostDialogAction::DeleteFiles(target_path.clone()));
                            next_dialog = None;
                        }
                        if ui.button("Abbrechen").clicked() {
                            next_dialog = None;
                        }
                    });
                });
        }

        ActiveDialog::StopConfirmation => {
            egui::Window::new("Test abbrechen")
                .collapsible(false)
                .resizable(false)
                .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
                .default_width(420.0)
                .show(ctx, |ui| {
                    ui.label(RichText::new("Möchten Sie den Test wirklich abbrechen?").strong());
                    ui.label("Der aktuelle Fortschritt geht verloren.");
                    ui.label("Die erstellten Testdateien bleiben erhalten.");
                    ui.add_space(10.0);
                    ui.horizontal(|ui| {
                        if ui
                            .button(
                                RichText::new("Test beenden")
                                    .color(Color32::from_rgb(220, 53, 69)),
                            )
                            .clicked()
                        {
                            action_after = Some(PostDialogAction::StopConfirmed);
                            next_dialog = None;
                        }
                        if ui.button("Abbrechen").clicked() {
                            next_dialog = None;
                        }
                    });
                });
        }

        ActiveDialog::ErrorDetail => {
            egui::Window::new("Fehler-Details")
                .collapsible(false)
                .resizable(true)
                .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
                .default_size([560.0, 420.0])
                .show(ctx, |ui| {
                    ui.label(
                        RichText::new(format!(
                            "Fehler während des Tests: {}",
                            app.errors.len()
                        ))
                        .strong(),
                    );
                    ui.add_space(6.0);
                    ScrollArea::vertical().max_height(320.0).show(ui, |ui| {
                        for (i, err) in app.errors.iter().enumerate() {
                            egui::Frame::group(ui.style()).show(ui, |ui| {
                                ui.label(
                                    RichText::new(format!("{}. {}", i + 1, err.filename))
                                        .strong()
                                        .color(Color32::from_rgb(220, 53, 69)),
                                );
                                ui.label(format!("Muster: {}", err.pattern));
                                ui.label(format!("Phase: {}", err.phase));
                                ui.label(format!("Details: {}", err.details));
                            });
                        }
                    });
                    ui.add_space(8.0);
                    if ui.button("Schließen").clicked() {
                        next_dialog = None;
                    }
                });
        }

        ActiveDialog::PatternRemovalConfirm {
            removed_names,
            new_selected,
            new_completed,
        } => {
            egui::Window::new("Pattern-Änderung")
                .collapsible(false)
                .resizable(false)
                .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
                .default_width(440.0)
                .show(ctx, |ui| {
                    ui.label(format!(
                        "Folgende Muster wurden bereits getestet:\n\n{}\n\n\
                         Durch Entfernen wird der Fortschritt für diese Muster verworfen.",
                        removed_names.join(", ")
                    ));
                    ui.add_space(10.0);
                    ui.horizontal(|ui| {
                        if ui.button("Fortfahren").clicked() {
                            action_after = Some(PostDialogAction::ApplyPatternUpdate {
                                selected: new_selected,
                                completed: new_completed,
                            });
                            next_dialog = None;
                        }
                        if ui.button("Abbrechen").clicked() {
                            next_dialog = None;
                        }
                    });
                });
        }

        ActiveDialog::CloseWhileRunning => {
            egui::Window::new("Test läuft")
                .collapsible(false)
                .resizable(false)
                .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
                .default_width(420.0)
                .show(ctx, |ui| {
                    ui.label(
                        "Ein Test läuft gerade. Möchten Sie wirklich beenden?\n\n\
                         Der Fortschritt wird gespeichert und kann später fortgesetzt werden.",
                    );
                    ui.add_space(10.0);
                    ui.horizontal(|ui| {
                        if ui.button("Speichern & Beenden").clicked() {
                            action_after = Some(PostDialogAction::SaveAndExit);
                            next_dialog = None;
                        }
                        if ui.button("Weiter testen").clicked() {
                            next_dialog = None;
                        }
                    });
                });
        }

        ActiveDialog::Completion { summary } => {
            let title = if summary.error_count == 0 {
                "Test erfolgreich abgeschlossen"
            } else {
                "Test mit Fehlern abgeschlossen"
            };
            egui::Window::new(title)
                .collapsible(false)
                .resizable(false)
                .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
                .default_width(440.0)
                .show(ctx, |ui| {
                    ui.label(format!("Dauer: {}", format_duration(summary.elapsed_seconds)));
                    ui.label(format!("Datenmenge: {}", format_bytes(summary.bytes_processed)));
                    ui.label(format!("Fehler: {}", summary.error_count));
                    if let Some(ref snap) = summary.health_after {
                        ui.label(format!("Health: {}", snap.summary_line()));
                    }
                    if let Some(ref delta) = summary.health_delta {
                        if delta.new_media_errors > 0 {
                            ui.label(
                                RichText::new(format!(
                                    "ACHTUNG: {} neue Media-Errors!",
                                    delta.new_media_errors
                                ))
                                .color(Color32::from_rgb(220, 53, 69))
                                .strong(),
                            );
                        }
                    }
                    ui.label(format!("Log: {}", summary.log_path.display()));
                    ui.add_space(10.0);
                    if ui.button("OK").clicked() {
                        next_dialog = None;
                    }
                });
        }

        ActiveDialog::Message {
            title,
            body,
            is_error,
        } => {
            egui::Window::new(title)
                .collapsible(false)
                .resizable(false)
                .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
                .default_width(420.0)
                .show(ctx, |ui| {
                    let text = if is_error {
                        RichText::new(body).color(Color32::from_rgb(220, 53, 69))
                    } else {
                        RichText::new(body)
                    };
                    ui.label(text);
                    ui.add_space(10.0);
                    if ui.button("OK").clicked() {
                        next_dialog = None;
                    }
                });
        }

        ActiveDialog::About => {
            egui::Window::new("Über DiskTest")
                .collapsible(false)
                .resizable(false)
                .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
                .default_width(360.0)
                .show(ctx, |ui| {
                    ui.heading("DiskTest");
                    ui.label("Version 2.0.0 (Rust + egui)");
                    ui.label("Nicht-destruktive Festplattentest-Anwendung");
                    ui.label("Inspiriert von Linux badblocks");
                    ui.add_space(10.0);
                    if ui.button("Schließen").clicked() {
                        next_dialog = None;
                    }
                });
        }
    }

    app.dialog = next_dialog;

    if let Some(action) = action_after {
        match action {
            PostDialogAction::StartProbe(gb) => app.start_probe(gb, ctx),
            PostDialogAction::CancelProbe => app.cancel_probe(),
            PostDialogAction::SelectDrive(path) => {
                app.target_path = path.clone();
                app.settings.set_last_path(&path);
                let _ = app.settings.save();
                app.refresh_path_stats();
                let sm = SessionManager::new(&path);
                if sm.exists() {
                    if let Ok(session) = sm.load() {
                        app.dialog = Some(ActiveDialog::SessionRestore { session });
                    }
                } else {
                    let file_size_bytes = app.file_size_mb * 1024 * 1024;
                    app.open_file_recovery_dialog(Path::new(&path), file_size_bytes, false);
                }
            }
            PostDialogAction::OpenDriveSelection => {
                app.dialog = Some(ActiveDialog::DriveSelection {
                    drives: app.available_drives.clone(),
                    selected: app.target_path.clone(),
                    selected_volume: VolumeInfo::unknown(),
                    cached_selected: String::new(),
                });
            }
            PostDialogAction::OpenSession(s) => app.handle_single_scanned_session(s),
            PostDialogAction::ResumeSession(session) => app.load_session_into_paused_ui(session),
            PostDialogAction::DeleteSessionFile(path) => {
                let _ = SessionManager::new(&path).delete();
                app.session_label.clear();
            }
            PostDialogAction::ContinueRecovery(info) => {
                if info.expand_smaller && !info.smaller_files.is_empty() {
                    app.start_file_expansion(info, ctx);
                } else {
                    app.finish_file_recovery(
                        info.target_path,
                        info.file_size_bytes,
                        info.overwrite_corrupted,
                    );
                }
            }
            PostDialogAction::FinishRecoveryAfterExpand {
                target,
                file_size,
                overwrite,
            } => app.finish_file_recovery(target, file_size, overwrite),
            PostDialogAction::ForceStartNewTest => app.check_pattern_suggestion_or_launch(ctx),
            PostDialogAction::AcceptRecommendedAndStart => {
                app.apply_recommended_patterns();
                app.launch_new_test(ctx);
            }
            PostDialogAction::LaunchNewTestDirect => app.launch_new_test(ctx),
            PostDialogAction::DeleteFiles(target) => app.execute_delete_files(&target),
            PostDialogAction::StopConfirmed => app.handle_stop_confirmed(),
            PostDialogAction::ApplyPatternUpdate {
                selected,
                completed,
            } => {
                app.selected_patterns = selected;
                app.completed_patterns = completed;
                app.push_pattern_update_if_paused();
            }
            PostDialogAction::SaveAndExit => {
                if let Some(ref ctrl) = app.engine_control {
                    ctrl.stop();
                }
                if let Some(handle) = app.engine_handle.take() {
                    let _ = handle.join();
                }
                app.allow_close = true;
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
        }
    }
}

enum PostDialogAction {
    StartProbe(f64),
    CancelProbe,
    SelectDrive(String),
    OpenDriveSelection,
    OpenSession(ScannedSession),
    ResumeSession(disktest_core::SessionData),
    DeleteSessionFile(String),
    ContinueRecovery(crate::app::RecoveryInfo),
    FinishRecoveryAfterExpand {
        target: std::path::PathBuf,
        file_size: u64,
        overwrite: bool,
    },
    ForceStartNewTest,
    AcceptRecommendedAndStart,
    LaunchNewTestDirect,
    DeleteFiles(std::path::PathBuf),
    StopConfirmed,
    ApplyPatternUpdate {
        selected: std::collections::HashSet<PatternType>,
        completed: Vec<String>,
    },
    SaveAndExit,
}
