//! The UI integration tests, one module per surface, linked into one test binary (`it`): one
//! executable to build and link instead of one per file. Run one module with
//! `cargo test -p filmcraft-ui-egui --test it <module>::`, one test with
//! `cargo test -p filmcraft-ui-egui --test it <module>::<test> -- --exact`.
//!
//! The modules run as threads of one process, so they share its data directory and lock folder
//! (`autosave::test_data_dir`, `filmcraft_locks::dir`), its temporary-file names that carry the
//! process id, the GPU lock and every process-wide static. A test whose process-wide state would
//! reach other modules' tests stays a binary of its own beside this folder, saying why at its top:
//! `robustness_ui.rs` (frame-job panics injected process-wide, the crash hook) and `play_ahead.rs`
//! (wall-clock device timing, a mixer that panics on purpose).

mod adjustment_duck_ui;
mod agent_contract;
mod animated_text_ui;
mod audio51_ui;
mod audio_fx_editor_ui;
mod auto_redact_ui;
mod caption_copy_paste_ui;
mod caption_export_ui;
mod caption_list_follow_ui;
mod caption_option_drag_ui;
mod caption_properties_ui;
mod caption_razor_ui;
mod captions_font_ui;
mod chrome_ui;
mod clip_audio_ui;
mod clip_dialogs_ui;
mod clipboard_paste_ui;
mod color_ui;
mod creator_tools_ui;
mod delete_caption_tracks_ui;
mod deselect_ui;
mod destinations_ui;
mod dialog_buttons_ui;
mod edit_point_menu_ui;
mod effect_color_hex_ui;
mod elements_ui;
mod escape_drag_ui;
mod essential_sound_ui;
mod export_menu_ui;
mod export_ui;
mod frame_export_ui;
mod generate_audio_ui;
mod generate_ui;
mod graphics_handles_ui;
mod graphics_notice_ui;
mod graphics_templates_ui;
mod graphics_ui;
mod growing_files_ui;
mod hot_number_ui;
mod input_meter_ui;
mod interchange_export_ui;
mod interface_zoom_ui;
mod keyboard_ui;
mod keyframes_ui;
mod links_ui;
mod marked_playback_position;
mod marker_edit_ui;
mod mask_roundness_ui;
mod masks_ui;
mod media_ui;
mod menus_ui;
mod meters_ui;
mod mixer_ui;
mod monitor_geometry;
mod motion_track_ui;
mod multicam_ui;
mod native_dialogs_ui;
mod native_menu_text_keys;
mod nest_editing_ui;
mod nest_rendering_ui;
mod nested_ui;
mod panels_ui;
mod par_ui;
mod perf_ui;
mod playback_clock_ui;
mod project_panel_ui;
mod properties_scroll_ui;
mod recipes_ui;
mod recovery_ui;
mod reframe_overlays_ui;
mod remix_ui;
mod review_ui;
mod safe_zones_ui;
mod save_conflict_ui;
mod script_ui;
mod scripted;
mod scrub_stream_ui;
mod sequence_tabs_ui;
mod sequence_ui;
mod settings_ui;
mod shared_docking_ui;
mod showcase_ui;
mod slip_monitor_ui;
mod source_drag_ui;
mod source_playback_ui;
mod support;
mod templates_ui;
mod timecode_ui;
mod timeline_drop_ui;
mod timeline_escape_ui;
mod timeline_gap_ui;
mod timeline_marquee_ui;
mod timeline_middle_pan_ui;
mod timeline_option_drag_ui;
mod timeline_scroll_ui;
mod timeline_tabs_ui;
mod timeline_track_height_ui;
mod timeline_transition_move_ui;
mod timeline_trim_ui;
mod timeline_work_area_ui;
mod track_color_ui;
mod track_select_drag_ui;
mod transcript_ui;
mod transform_handles_ui;
mod transition_drop_ui;
mod transitions_ui;
mod trim_monitor_frames_ui;
mod tts_ui;
mod ui_control_input;
mod ui_dock_resize;
mod ui_keyboard_focus;
mod unlink_ui;
mod view_ui;
mod voiceover_ui;
mod vr_gradient_points_ui;
mod workspaces_ui;
