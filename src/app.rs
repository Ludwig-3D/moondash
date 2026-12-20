mod activity;
mod afc;
mod dev;
mod pi_power;
mod pin_retry;
mod stats;
mod system;

use crate::icons;
use crate::print_files::{self, array};
use crate::{
    ColorSwatch, FilamentSensor, HistoryStatus, I18n, InfoRow, Lane, McuResource, Moondash, Motion,
    Notification, Palette, PrintTool, ResourceMetric, Row, ShortcutOption, TabItem, Typography,
    UpdateDetails, UpdateService, WifiEntry, config, input_idle, locale,
    logging::Change,
    mesh_view,
    moonraker::{self, Call, Event},
    network, renderer, resources, shortcuts, skip_objects, theme, tools, updates, version,
    wayland_output, wayland_power, webcam,
};
use serde_json::{Map, Value, json};
use slint::{ComponentHandle, Image, Model, ModelRc, SharedString, Timer, TimerMode, VecModel};
use std::{
    cell::{Cell, RefCell},
    collections::{HashMap, HashSet},
    fs, io,
    path::{Path, PathBuf},
    rc::Rc,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    time::{Duration, Instant, SystemTime},
};
use tokio::{
    runtime::Handle,
    sync::{mpsc as async_mpsc, watch},
};

const DEFAULT_CONFIG: &str = "[websocket]\nip: 127.0.0.1:7125\n\n[styling]\ndarkmode: true\n\n[system]\nlanguage: en\nuse_idle_timeout: true\nidle_timeout: 900\nidle_unlock: 500\n";
const NOTIFICATION_DISMISSALS: &str = "notification_dismissals";
const RESOURCE_HISTORY_PAGE_SIZE: usize = 500;

pub struct App {
    _timer: Timer,
    _state: Rc<RefCell<State>>,
    pub mesh_scene: mesh_view::SceneHandle,
}

#[derive(Default)]
struct Dialog {
    action: String,
    argument: String,
}

enum Background {
    Reply(String, Result<Value, String>),
    Image(String, Result<Vec<u8>, String>),
    Sleeping(bool),
    PiUndervoltage(bool),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum UpdateRequest {
    Status,
    Refresh,
    Install,
}

struct State {
    config_path: PathBuf,
    config_modified: Option<SystemTime>,
    config: Value,
    endpoint: watch::Sender<String>,
    calls: async_mpsc::Sender<Call>,
    runtime: Handle,
    background: mpsc::Sender<Background>,
    http: reqwest::Client,
    webcam_http: reqwest::Client,
    idle_config: Arc<Mutex<Value>>,
    manual_sleep: Arc<AtomicBool>,
    online: bool,
    status: Map<String, Value>,
    moonraker_warnings: Value,
    dismissed_notifications: HashSet<String>,
    test_notifications: Vec<&'static dev::TestNotification>,
    page: String,
    tab: String,
    folder: String,
    file_listing: Value,
    file_history: Value,
    file_history_checked: Option<Instant>,
    browsing_folder: String,
    browse_entries: Vec<String>,
    destination_folder: String,
    print_mapping: Option<String>,
    filter: String,
    file_sort: u8,
    file_details: HashMap<String, Value>,
    file_previews: HashMap<String, Image>,
    requested_files: HashSet<String>,
    motion_busy: bool,
    afc_unit: String,
    /// Lanes running TOOL_LOAD ("load") or LANE_UNLOAD ("eject").
    afc_busy: HashMap<String, &'static str>,
    /// Units and lanes last pushed to the UI.
    afc_shown: Vec<(String, Vec<Lane>)>,
    /// Which lanes had filament at the last update, and lanes with new filament
    /// waiting for their lane dialog.
    afc_filament: Option<HashMap<String, bool>>,
    afc_pending: HashSet<String>,
    /// Lane of the open lane or Infinite Spool dialog.
    afc_dialog_lane: String,
    /// Lane whose dialog opened by itself for new filament; it closes again once
    /// another tool gives the lane a color.
    afc_auto_lane: Option<String>,
    /// Dev page AFC simulation and its pending command replies.
    afc_simulation: RefCell<Option<afc::AfcSimulation>>,
    sim_replies: RefCell<Vec<afc::SimReply>>,
    tool_view: String,
    mesh_preview: RefCell<Vec<Vec<f64>>>,
    /// Dev page print simulation; print controls update it instead of the printer.
    simulation: RefCell<Option<Simulation>>,
    /// Last real printer status while a simulation patches what the UI shows.
    real_status: Map<String, Value>,
    mesh_surface: Option<mesh_view::Surface>,
    mesh_scene: mesh_view::SceneHandle,
    queue: Value,
    network: Value,
    /// Connection status for the shortcut bar's network button (Null while unknown),
    /// when it was last requested, and the dev page's simulated state ("" for real).
    network_status: Value,
    network_status_at: Option<Instant>,
    network_sim: String,
    updates: Value,
    update_request: Option<UpdateRequest>,
    external_update: Option<u64>,
    external_update_application: String,
    update_log: Rc<VecModel<SharedString>>,
    update_failed: bool,
    update_restart_available: bool,
    host: Value,
    resource_history_totals: Value,
    resource_history_jobs: Vec<Value>,
    resource_history_expected: Option<usize>,
    resource_history_pages: resources::HistoryPages,
    resource_history_checked: Option<Instant>,
    resource_history_loaded: bool,
    resource_history_partial: bool,
    resource_history_loading: bool,
    resource_history_unavailable: bool,
    resource_history_stale: bool,
    dialog: Dialog,
    pin_retry: pin_retry::PinRetry,
    shortcut_editing: Option<String>,
    edited_speed_percent: Option<i32>,
    initial_speed_acceleration: Option<f64>,
    filename: String,
    metadata: Value,
    jog_step: f64,
    /// Display rotation last handed to the compositor; `None` until the first config load.
    applied_rotation: Option<u16>,
    rotation_in_flight: bool,
    config_checked: Instant,
    refresh_at: Instant,
    webcams: Vec<webcam::Camera>,
    webcam_id: Option<String>,
    webcams_pending: bool,
    webcam_feed: Option<webcam::Feed>,
    pid_heater: String,
    pid_target: String,
    pid_running: bool,
    pid_complete: bool,
    dev_tab: String,
    dev_frozen: Option<[Value; dev::TABS.len()]>,
    dev_dirty: bool,
    dev_rendered_at: Instant,
    dev_shown: Value,
    dev_expanded: HashSet<String>,
    dev_tree_changed: bool,
}

pub fn start(
    ui: &Moondash,
    path: PathBuf,
    runtime: Handle,
) -> Result<App, Box<dyn std::error::Error>> {
    system::mark_start();
    let (events_tx, events_rx) = mpsc::channel();
    let (background, background_rx) = mpsc::channel();
    let (calls, calls_rx) = async_mpsc::channel(32);
    let (endpoint, endpoint_rx) = watch::channel(String::new());
    let idle_config = Arc::new(Mutex::new(Value::Null));
    let manual_sleep = Arc::new(AtomicBool::new(false));
    let mesh_scene = Rc::new(RefCell::new(mesh_view::Scene::default()));

    let state = Rc::new(RefCell::new(State {
        config_path: path,
        config_modified: None,
        config: Value::Null,
        endpoint,
        calls,
        runtime: runtime.clone(),
        background: background.clone(),
        http: reqwest::Client::builder()
            .timeout(Duration::from_secs(8))
            .build()?,
        webcam_http: reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(4))
            .read_timeout(Duration::from_secs(5))
            .build()?,
        idle_config: idle_config.clone(),
        manual_sleep: manual_sleep.clone(),
        online: false,
        status: Map::new(),
        moonraker_warnings: Value::Null,
        dismissed_notifications: HashSet::new(),
        test_notifications: Vec::new(),
        page: "home".into(),
        tab: String::new(),
        folder: String::new(),
        file_listing: Value::Null,
        file_history: Value::Null,
        file_history_checked: None,
        browsing_folder: String::new(),
        browse_entries: Vec::new(),
        destination_folder: String::new(),
        print_mapping: None,
        filter: String::new(),
        file_sort: 0,
        file_details: HashMap::new(),
        file_previews: HashMap::new(),
        requested_files: HashSet::new(),
        motion_busy: false,
        afc_unit: String::new(),
        afc_busy: HashMap::new(),
        afc_shown: Vec::new(),
        afc_filament: None,
        afc_pending: HashSet::new(),
        afc_dialog_lane: String::new(),
        afc_auto_lane: None,
        afc_simulation: RefCell::default(),
        sim_replies: RefCell::default(),
        tool_view: String::new(),
        mesh_preview: RefCell::default(),
        simulation: RefCell::default(),
        real_status: Map::new(),
        mesh_surface: None,
        mesh_scene: mesh_scene.clone(),
        queue: Value::Null,
        network: Value::Null,
        network_status: Value::Null,
        network_status_at: None,
        network_sim: String::new(),
        updates: Value::Null,
        update_request: None,
        external_update: None,
        external_update_application: String::new(),
        update_log: Rc::new(VecModel::default()),
        update_failed: false,
        update_restart_available: false,
        host: Value::Null,
        resource_history_totals: Value::Null,
        resource_history_jobs: Vec::new(),
        resource_history_expected: None,
        resource_history_pages: resources::HistoryPages::default(),
        resource_history_checked: None,
        resource_history_loaded: false,
        resource_history_partial: false,
        resource_history_loading: false,
        resource_history_unavailable: false,
        resource_history_stale: false,
        dialog: Dialog::default(),
        pin_retry: pin_retry::PinRetry::default(),
        shortcut_editing: None,
        edited_speed_percent: None,
        initial_speed_acceleration: None,
        filename: String::new(),
        metadata: Value::Null,
        jog_step: 10.,
        applied_rotation: None,
        rotation_in_flight: false,
        config_checked: Instant::now(),
        refresh_at: Instant::now(),
        webcams: Vec::new(),
        webcam_id: None,
        webcams_pending: false,
        webcam_feed: None,
        pid_heater: String::new(),
        pid_target: String::new(),
        pid_running: false,
        pid_complete: false,
        dev_tab: "other".into(),
        dev_frozen: None,
        dev_dirty: false,
        dev_rendered_at: Instant::now(),
        dev_shown: Value::Null,
        dev_expanded: HashSet::new(),
        dev_tree_changed: false,
    }));

    ui.global::<I18n>()
        .on_lookup(|key, german| locale::text(key.as_str(), german).into());
    ui.set_display_scale_min(config::MIN_DISPLAY_SCALE);
    ui.set_display_scale_max(config::MAX_DISPLAY_SCALE);
    ui.set_font_scale_min(config::MIN_FONT_SCALE);
    ui.set_font_scale_max(config::MAX_FONT_SCALE);
    ui.set_physical_keyboard(input_idle::has_physical_keyboard());
    state.borrow_mut().load_config(ui, true);
    runtime.spawn(moonraker::run(endpoint_rx, calls_rx, events_tx));
    runtime.spawn(pi_power::watch(background.clone()));
    if std::env::var_os("WAYLAND_DISPLAY").is_some() {
        start_display_watcher(idle_config, manual_sleep, background);
    }

    let weak = ui.as_weak();
    let shared = state.clone();
    ui.on_navigate(move |page, tab| {
        if let Some(ui) = weak.upgrade() {
            shared
                .borrow_mut()
                .navigate(&ui, page.as_str(), tab.as_str());
        }
    });
    let weak = ui.as_weak();
    let shared = state.clone();
    ui.on_action(move |action, argument| {
        if let Some(ui) = weak.upgrade() {
            let mut state = shared.borrow_mut();
            activity::pressed(&action, &argument, &state.page, &state.tab);
            state.action(&ui, action.as_str(), argument.as_str());
        }
    });
    let weak = ui.as_weak();
    let shared = state.clone();
    ui.on_dialog_submit(move |value, queue| {
        if let Some(ui) = weak.upgrade() {
            let mut state = shared.borrow_mut();
            activity::submitted(
                &ui.get_dialog_mode(),
                &state.dialog.action,
                &state.dialog.argument,
            );
            state.submit(&ui, value.as_str(), queue);
        }
    });
    let weak = ui.as_weak();
    let shared = state.clone();
    ui.on_adjust_speed(move |step| {
        if let Some(ui) = weak.upgrade() {
            log::info!(target: "moondash::ui", "adjusted print speed step={step}");
            let percent = ui.get_speed_target().saturating_add(step).max(1);
            shared.borrow_mut().edited_speed_percent = Some(percent);
            ui.set_speed_target(percent);
        }
    });
    ui.on_format_speed_percent(|percent| format_speed_percent(percent).into());
    let weak = ui.as_weak();
    ui.global::<Motion>().on_fade_out(move || {
        if let Some(ui) = weak.upgrade() {
            snapshot_fade(&ui);
        }
    });
    let weak = ui.as_weak();
    ui.on_dialog_close(move || {
        if let Some(ui) = weak.upgrade()
            && !ui.get_file_busy()
            && !ui.get_power_busy()
        {
            activity::closed(&ui.get_dialog_mode());
            fade_dialog_out(&ui);
            ui.set_keyboard_target("".into());
            ui.set_dialog_mode("".into());
            ui.set_folder_picker(false);
            ui.set_print_lane_picker(false);
        }
    });
    let weak = ui.as_weak();
    ui.on_erase_key(move || {
        if let Some(ui) = weak.upgrade() {
            let mut value = ui.get_dialog_value().to_string();
            value.pop();
            ui.set_dialog_value(value.into());
        }
    });

    let weak = ui.as_weak();
    let shared = state.clone();
    ui.on_filter_edited(move |value| {
        if let Some(ui) = weak.upgrade() {
            shared.borrow_mut().filter_files(&ui, value.as_str());
        }
    });
    let weak = ui.as_weak();
    let shared = state.clone();
    ui.on_keyboard_erase(move |target| {
        let Some(ui) = weak.upgrade() else {
            return;
        };
        match target.as_str() {
            "shortcut-input" => {
                ui.set_shortcut_input(without_last(ui.get_shortcut_input()).into());
                return;
            }
            "shortcut-filter" => {
                ui.set_shortcut_picker_filter(without_last(ui.get_shortcut_picker_filter()).into());
                return;
            }
            "wifi-ssid" => {
                ui.set_network_ssid(without_last(ui.get_network_ssid()).into());
                return;
            }
            "wifi-password" => {
                ui.set_network_password(without_last(ui.get_network_password()).into());
                return;
            }
            _ => {}
        }
        let mut state = shared.borrow_mut();
        match target.as_str() {
            "filter" => state.filter_files(&ui, &without_last(ui.get_filter())),
            "move-name" => ui.set_move_name(without_last(ui.get_move_name()).into()),
            "folder-name" => ui.set_folder_name(without_last(ui.get_folder_name()).into()),
            _ => return,
        }
        state.validate_picker(&ui);
    });
    ui.on_remove_acceleration_digit(|value| without_last(value).into());
    let weak = ui.as_weak();
    let shared = state.clone();
    ui.on_picker_edited(move || {
        if let Some(ui) = weak.upgrade() {
            shared.borrow().validate_picker(&ui);
        }
    });

    let weak = ui.as_weak();
    let shared = state.clone();
    ui.on_webcam_frame_tick(move |width, height| {
        if let Some(ui) = weak.upgrade() {
            shared.borrow_mut().present_webcam_frame(&ui, width, height);
        }
    });

    let weak = ui.as_weak();
    let shared = state.clone();
    let mesh_scene_for_rotation = mesh_scene.clone();
    ui.on_rotate_mesh(move |yaw, pitch, zoom, viewport_width, viewport_height| {
        if let Some(ui) = weak.upgrade() {
            let rendered = shared.borrow().mesh_surface.as_ref().map(|surface| {
                surface.render_in_view(yaw, pitch, zoom, viewport_width, viewport_height)
            });
            if let Some((geometry, markers)) = rendered {
                mesh_scene_for_rotation
                    .borrow_mut()
                    .set_geometry(Some(geometry));
                ui.set_tool_mesh_markers(ModelRc::new(VecModel::from(markers)));
            }
        }
    });

    let timer = Timer::default();
    let weak = ui.as_weak();
    let shared = state.clone();
    timer.start(TimerMode::Repeated, Duration::from_millis(75), move || {
        let Some(ui) = weak.upgrade() else {
            return;
        };
        let mut state = shared.borrow_mut();
        let mut latest_status = None;
        for event in events_rx.try_iter().take(64) {
            match event {
                Event::Status(status) => latest_status = Some(status),
                event => {
                    if let Some(status) = latest_status.take() {
                        state.set_status(&ui, status);
                    }
                    state.event(&ui, event);
                }
            }
        }
        if let Some(status) = latest_status {
            state.set_status(&ui, status);
        }
        for event in background_rx.try_iter().take(32) {
            state.background_event(&ui, event);
        }
        state.tick(&ui);
    });
    Ok(App {
        _timer: timer,
        _state: state,
        mesh_scene,
    })
}

impl State {
    fn load_config(&mut self, ui: &Moondash, force: bool) {
        let modified = fs::metadata(&self.config_path)
            .and_then(|metadata| metadata.modified())
            .ok();
        if !force && self.config_modified == modified {
            return;
        }
        self.config_modified = modified;

        let text = match fs::read_to_string(&self.config_path) {
            Ok(text) => text,
            Err(error) if error.kind() == io::ErrorKind::NotFound => DEFAULT_CONFIG.to_owned(),
            Err(error) => {
                log::warn!(target: "moondash::config", "could not read configuration: {}", error.kind());
                ui.set_message(format!("{}: {error}", self.config_path.display()).into());
                DEFAULT_CONFIG.to_owned()
            }
        };
        match config::parse(&text) {
            Ok(value) => {
                self.config = value;
                ui.set_config_text(text.into());
            }
            Err(error) => {
                log::warn!(target: "moondash::config", "configuration could not be parsed");
                ui.set_message(error.into());
                if force {
                    ui.set_config_text(text.into());
                }
                if self.config.is_null() {
                    self.config = config::default_config();
                }
            }
        }
        if let Ok(mut config) = self.idle_config.lock() {
            *config = self.config["system"].clone();
        }
        let host = self.config["websocket"]["ip"]
            .as_str()
            .unwrap_or("127.0.0.1:7125")
            .to_owned();
        if self.endpoint.send_if_modified(|endpoint| {
            if *endpoint == host {
                return false;
            }
            *endpoint = host;
            true
        }) {
            log::info!(target: "moondash::config", "Moonraker endpoint changed");
            self.dismissed_notifications.clear();
        }

        self.apply_rotation();

        let dark = self.config["styling"]["darkmode"].as_bool().unwrap_or(true);
        ui.set_dark(dark);
        // The software renderer repaints whole regions per frame, too slow to animate.
        let software = matches!(renderer::active(), Some((renderer::Renderer::Software, _)));
        let animations = self.config["styling"]["animations"]
            .as_bool()
            .unwrap_or(true);
        ui.global::<Motion>().set_enabled(animations && !software);
        let palette = ui.global::<Palette>();
        palette.set_dark(dark);
        let [primary, secondary] = theme::theme_defaults(dark);
        palette.set_accent(config_color(&self.config["styling"]["primary"], primary));
        let language = match self.config["system"]["language"].as_str() {
            Some(language @ ("en" | "de")) => language,
            _ => ["LC_ALL", "LC_MESSAGES", "LANG"]
                .into_iter()
                .find_map(|key| std::env::var(key).ok().filter(|value| !value.is_empty()))
                .filter(|locale| locale.split(['_', '-', '.', '@']).next() == Some("de"))
                .map_or("en", |_| "de"),
        };
        ui.global::<I18n>().set_language(language.into());
        ui.set_debug(self.config["dev"]["debug"].as_bool().unwrap_or(false));
        if !ui.get_debug() {
            self.test_notifications.clear();
        }
        ui.set_force_touch_keyboard(
            self.config["dev"]["force_touch_keyboard"]
                .as_bool()
                .unwrap_or(false),
        );
        if let Some(logo) = theme::custom_logo(&self.config_path) {
            ui.set_logo(logo);
        }
        palette.set_secondary(config_color(
            &self.config["styling"]["secondary"],
            secondary,
        ));
        ui.set_display_scale(config::display_scale(&self.config));
        ui.global::<Typography>()
            .set_percent(config::font_scale(&self.config));
        ui.window().request_redraw();
        // Older configurations used display profiles to choose the print-file grid.
        let profile = self.config["system"]["display_profile"]
            .as_str()
            .or_else(|| self.config["styling"]["display_profile"].as_str())
            .unwrap_or("auto");
        let (rows, cols) = match profile {
            "small" => (2, 3),
            "normal" => (3, 4),
            "highres" => (4, 6),
            _ => (0, 0),
        };
        ui.set_file_rows_config(
            config_int(&self.config["styling"]["printfiles_grid_row"], 8).unwrap_or(rows),
        );
        ui.set_file_columns_config(
            config_int(&self.config["styling"]["printfiles_grid_columns"], 8).unwrap_or(cols),
        );
        self.update_shortcuts(ui);
        self.update_notifications(ui);
        self.render_rows(ui);
    }

    fn tick(&mut self, ui: &Moondash) {
        let simulation = self
            .simulation
            .borrow()
            .as_ref()
            .map(|simulation| (simulation.stopped, simulation.due()));
        // AFC simulation: deliver finished commands and show their effect.
        let due: Vec<String> = {
            let mut replies = self.sim_replies.borrow_mut();
            let (ready, waiting): (Vec<_>, Vec<_>) = replies
                .drain(..)
                .partition(|reply| reply.due <= Instant::now());
            *replies = waiting;
            ready.into_iter().map(|reply| reply.tag).collect()
        };
        let afc_changed = self
            .afc_simulation
            .borrow()
            .as_ref()
            .is_some_and(|simulation| simulation.changed);
        if afc_changed {
            self.set_status(ui, self.real_status.clone());
        }
        for tag in due {
            self.reply(ui, &tag, Ok(json!("ok")));
        }
        match simulation {
            Some((true, _)) => self.stop_simulation(ui),
            Some((false, true)) => {
                if let Some(simulation) = self.simulation.borrow_mut().as_mut() {
                    simulation.refreshed = Instant::now();
                }
                self.set_status(ui, self.real_status.clone());
            }
            _ => {}
        }
        if ui.get_locked() {
            self.update_lock_screen(ui);
        }
        // The system tab shows live process stats, so it refreshes even without printer updates.
        if self.page == "debug"
            && (self.dev_dirty || self.dev_tab == "system")
            && self.dev_rendered_at.elapsed() >= Duration::from_secs(1)
        {
            self.render_dev(ui);
        }
        if self.config_checked.elapsed() >= Duration::from_secs(1) {
            self.config_checked = Instant::now();
            ui.set_physical_keyboard(input_idle::has_physical_keyboard());
            self.load_config(ui, false);
        }
        if self.page == "files" && self.online {
            self.load_visible_file_details(ui);
        }
        // Network button: a light status check; the network page refreshes everything.
        if self
            .network_status_at
            .is_none_or(|at| at.elapsed() >= Duration::from_secs(10))
        {
            self.network_status_at = Some(Instant::now());
            if (self.page.as_str(), self.tab.as_str()) != ("settings", "network") {
                let tx = self.background.clone();
                self.runtime.spawn(async move {
                    let status = network::get_network_status()
                        .await
                        .map(|status| json!(status));
                    let _ = tx.send(Background::Reply("network-status".into(), status));
                });
            }
        }
        if self.refresh_at.elapsed() >= Duration::from_secs(10) {
            self.refresh_at = Instant::now();
            if self.online {
                self.request_moonraker_warnings();
            }
            match (self.page.as_str(), self.tab.as_str()) {
                ("settings", "network") => self.network_action(ui, "network", "", ""),
                ("settings", "tools") => self.request_webcams(ui),
                ("settings", "host") if self.online => {
                    self.request_host_metrics(ui);
                    if !self.resource_history_loading
                        && self
                            .resource_history_checked
                            .is_none_or(|checked| checked.elapsed() >= Duration::from_secs(60))
                    {
                        self.request_resource_history(ui);
                    }
                }
                ("home", _) | ("tune", "queue") if self.online => {
                    if self.page == "home" && self.dashboard_stats_enabled() {
                        self.request_host_metrics(ui);
                    }
                    self.call(ui, "server.job_queue.status", json!({}), "queue")
                }
                _ => {}
            }
        }
    }

    fn present_webcam_frame(&mut self, ui: &Moondash, width: f32, height: f32) {
        let Some(feed) = self.webcam_feed.as_mut() else {
            return;
        };
        let scale = ui.window().scale_factor();
        feed.set_viewport((
            (width * scale).ceil() as u32,
            (height * scale).ceil() as u32,
        ));
        let mut presented_live = false;
        if let Some(frame) = feed.next() {
            match frame {
                Ok((image, live)) => {
                    ui.set_tool_image(image);
                    presented_live = live;
                    let status = if live { "live" } else { "snapshot" };
                    if ui.get_tool_webcam_status() != status {
                        ui.set_tool_webcam_status(status.into());
                    }
                }
                Err(()) => ui.set_tool_webcam_status("unavailable".into()),
            }
        }
        let live = ui.get_tool_webcam_status() == "live";
        if let Some(fps) = feed.preview_fps(live, presented_live) {
            ui.set_tool_webcam_fps(fps);
        } else if !live && ui.get_tool_webcam_fps() >= 0 {
            ui.set_tool_webcam_fps(-1);
        }
    }

    fn navigate(&mut self, ui: &Moondash, page: &str, tab: &str) {
        log::info!(target: "moondash::ui", "Opened {}", activity::screen(page, tab));
        if ui.get_shortcut_editor() && (page, tab) != ("settings", "shortcuts") {
            fade_dialog_out(ui);
            ui.set_shortcut_editor(false);
            ui.set_keyboard_target("".into());
        }
        let (page_direction, tab_direction) = slide_direction((&self.page, &self.tab), (page, tab));
        if (page_direction, tab_direction) != (0, 0) {
            capture_transition_snapshot(ui);
        }
        ui.set_page_direction(page_direction);
        ui.set_tab_direction(tab_direction);
        ui.set_tool_direction(0);
        self.close_skip_dialog(ui);
        self.page = page.into();
        self.tab = tab.into();
        ui.set_page(page.into());
        ui.set_tab(tab.into());
        self.update_page_tabs(ui);
        if (page, tab) == ("tune", "afc") {
            self.update_afc(ui);
        }
        if (page, tab) != ("settings", "tools") {
            self.close_mesh_view(ui);
            self.webcams.clear();
            self.webcam_id = None;
            self.webcam_feed = None;
            self.tool_view.clear();
            ui.set_tool_title("".into());
            ui.set_tool_image(Image::default());
        }
        self.refresh(ui);
        if page == "debug" {
            self.render_dev(ui);
        }
    }

    /// Configured lock: "off", "swipe" or "pin". Unusable stored PINs fall back to swipe.
    fn lock_mode(&self) -> &'static str {
        match self.config["system"]["lock_mode"].as_str() {
            Some("off") => "off",
            Some("pin") if self.lock_pin().is_some() => "pin",
            _ => "swipe",
        }
    }

    fn lock_pin(&self) -> Option<String> {
        let pin = match &self.config["system"]["lock_pin"] {
            Value::String(pin) => pin.trim().to_owned(),
            Value::Number(pin) => pin.to_string(),
            _ => return None,
        };
        ((4..=8).contains(&pin.len()) && pin.bytes().all(|byte| byte.is_ascii_digit()))
            .then_some(pin)
    }

    fn update_pin_retry(&self, ui: &Moondash) {
        let seconds = self.pin_retry.remaining_seconds(Instant::now());
        let retry = if seconds == 0 {
            String::new()
        } else {
            tr(ui, "lock_retry_in").replace("{time}", &pin_retry::countdown(seconds))
        };
        if ui.get_lock_retry() != retry.as_str() {
            ui.set_lock_retry(retry.into());
        }
    }

    fn lock(&mut self, ui: &Moondash) {
        log::info!(target: "moondash::ui", "Locked screen ({})", self.lock_mode());
        fade_dialog_out(ui);
        ui.set_keyboard_target("".into());
        self.update_lock_screen(ui);
        ui.set_locked(true);
    }

    fn unlock(&mut self, ui: &Moondash, pin: &str) {
        if !ui.get_locked() {
            return;
        }
        if let Some(expected) = self
            .lock_pin()
            .filter(|_| self.config["system"]["lock_mode"] == "pin")
        {
            let now = Instant::now();
            if self.pin_retry.remaining_seconds(now) != 0 {
                return;
            }
            if pin != expected {
                self.pin_retry.fail(now);
                self.update_pin_retry(ui);
                ui.set_lock_error_serial(ui.get_lock_error_serial().wrapping_add(1));
                log::info!(target: "moondash::ui", "Wrong lock screen PIN. Retrying in {}s", self.pin_retry.remaining_seconds(now));
                return;
            }
        }
        log::info!(target: "moondash::ui", "Unlocked screen");
        snapshot_fade(ui);
        self.pin_retry = pin_retry::PinRetry::default();
        self.update_pin_retry(ui);
        ui.set_locked(false);
    }

    /// End the print simulation and show the real printer state again.
    fn stop_simulation(&mut self, ui: &Moondash) {
        if self.simulation.borrow_mut().take().is_some() {
            log::info!(target: "moondash::ui", "Print simulation stopped");
            ui.set_dev_simulating(false);
            let real = if self.afc_simulation.borrow().is_some() {
                self.real_status.clone()
            } else {
                std::mem::take(&mut self.real_status)
            };
            self.set_status(ui, real);
        }
    }

    /// Rows of the dev page's Display & lock card.
    fn render_display_card(&self, ui: &Moondash) {
        let system = &self.config["system"];
        let lock = match self.lock_mode() {
            "off" => tr(ui, "lock_off"),
            "pin" => tr(ui, "lock_pin_option"),
            _ => tr(ui, "lock_swipe_option"),
        };
        let sleep = if system["use_idle_timeout"].as_bool().unwrap_or(true) {
            format!("{} s", system["idle_timeout"].as_u64().unwrap_or(900))
        } else {
            tr(ui, "off").to_owned()
        };
        let power = if std::env::var_os("WAYLAND_DISPLAY").is_some() {
            "Wayland"
        } else {
            tr(ui, "dev_display_unavailable")
        };
        let rows = [
            (tr(ui, "lock_screen"), lock.to_owned()),
            (tr(ui, "dev_display_sleep"), sleep),
            (tr(ui, "dev_display_power"), power.to_owned()),
            (
                tr(ui, "dev_physical_keyboard"),
                tr(
                    ui,
                    if ui.get_physical_keyboard() {
                        "dev_keyboard_attached"
                    } else {
                        "dev_keyboard_missing"
                    },
                )
                .to_owned(),
            ),
        ]
        .map(|(label, value)| InfoRow {
            label: label.into(),
            value: value.into(),
        });
        set_model(&ui.get_dev_display_rows(), &rows, |model| {
            ui.set_dev_display_rows(model)
        });
    }

    /// Clock, date and printer status shown on the lock screen.
    fn update_lock_screen(&self, ui: &Moondash) {
        let pin_length = if self.config["system"]["lock_mode"] == "pin" {
            self.lock_pin().map_or(0, |pin| pin.len() as i32)
        } else {
            0
        };
        ui.set_lock_pin_length(pin_length);
        self.update_pin_retry(ui);
        let german = ui.global::<I18n>().get_german();
        let now = chrono::Local::now();
        let time = now.format("%H:%M").to_string();
        let date = lock_date(&now, german);
        let state = self.object("print_stats")["state"]
            .as_str()
            .unwrap_or_default();
        let klippy = self.object("webhooks")["state"]
            .as_str()
            .unwrap_or_default();
        let title = if !self.online {
            tr(ui, "moonraker_is_disconnected")
        } else if klippy != "ready" {
            tr(ui, "klipper_is_not_ready")
        } else {
            match state {
                "complete" => tr(ui, "lock_state_complete"),
                "paused" => tr(ui, "lock_state_paused"),
                _ => tr(ui, "lock_state_ready"),
            }
        };
        let heater = |key: &str, label: &str| {
            let data = self.object(key);
            let current = number(&data["temperature"])?;
            let target = number(&data["target"]).unwrap_or_default();
            Some(if target > 0. {
                format!("{label} {current:.0}/{target:.0}°C")
            } else {
                format!("{label} {current:.0}°C")
            })
        };
        let mut detail = [
            heater("extruder", tr(ui, "lock_nozzle")),
            heater("heater_bed", tr(ui, "lock_bed")),
        ]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>();
        if state == "paused" {
            detail.insert(0, tr(ui, "lock_state_paused").to_owned());
        }
        let detail = detail.join(" · ");
        if ui.get_lock_time() != time.as_str() {
            ui.set_lock_time(time.into());
        }
        if ui.get_lock_date() != date.as_str() {
            ui.set_lock_date(date.into());
        }
        if ui.get_lock_status_title() != title {
            ui.set_lock_status_title(title.into());
        }
        if ui.get_lock_status_detail() != detail.as_str() {
            ui.set_lock_status_detail(detail.into());
        }
    }

    /// Tab bar entries for the current page; Objects and Queue only appear while open.
    fn update_page_tabs(&self, ui: &Moondash) {
        let tabs: &[(&str, &str)] = match self.page.as_str() {
            "tune" => &[
                ("motion", "controls"),
                ("afc", "filament"),
                ("print", "print_options"),
                ("objects", "objects"),
                ("queue", "job_queue"),
            ],
            "settings" => &[
                ("network", "network"),
                ("config", "settings"),
                ("tools", "tools"),
                ("host", "resources"),
                ("shortcuts", "shortcuts"),
                ("updates", "updates"),
            ],
            _ => &[],
        };
        let rows = tabs
            .iter()
            .filter(|(key, _)| match *key {
                "afc" => ui.get_has_afc(),
                "objects" | "queue" => self.tab == *key,
                _ => true,
            })
            .map(|(key, text_key)| TabItem {
                key: (*key).into(),
                text_key: (*text_key).into(),
                label: Default::default(),
            })
            .collect::<Vec<_>>();
        set_model(&ui.get_page_tabs(), &rows, |model| ui.set_page_tabs(model));
    }

    fn refresh(&mut self, ui: &Moondash) {
        self.refresh_at = Instant::now();
        match (self.page.as_str(), self.tab.as_str()) {
            ("files", _) if self.online => {
                if self.file_listing.is_null() {
                    ui.set_file_loading(true);
                }
                if !self.try_call(ui, "server.files.list", json!({}), "file-list") {
                    ui.set_file_loading(false);
                }
                if self
                    .file_history_checked
                    .is_none_or(|checked| checked.elapsed() >= Duration::from_secs(30))
                {
                    self.file_history_checked = Some(Instant::now());
                    self.call(
                        ui,
                        "server.history.list",
                        json!({"limit":100,"order":"desc"}),
                        "file-history",
                    );
                }
            }
            ("home", _) | ("tune", "queue") if self.online => {
                if self.page == "home" && self.dashboard_stats_enabled() {
                    self.request_host_metrics(ui);
                }
                self.call(ui, "server.job_queue.status", json!({}), "queue")
            }
            ("settings", "network") => {
                self.network_action(ui, "network", "", "");
                // CAN traffic comes from Moonraker's proc stats.
                if self.online {
                    self.call(ui, "machine.proc_stats", json!({}), "host-stats");
                }
            }
            ("settings", "updates") if self.online => {
                self.request_updates(ui, UpdateRequest::Status)
            }
            ("settings", "host") if self.online => {
                self.call(ui, "machine.system_info", json!({}), "host-info");
                self.request_host_metrics(ui);
                self.request_resource_history(ui);
            }
            ("settings", "tools") => self.request_webcams(ui),
            ("debug", _) if self.online => {
                self.call(ui, "machine.proc_stats", json!({}), "host-stats")
            }
            _ => {}
        }
        self.update_dashboard_stats(ui);
        self.render_rows(ui);
    }

    fn request_host_metrics(&self, ui: &Moondash) {
        self.call(ui, "machine.proc_stats", json!({}), "host-stats");
        self.call(
            ui,
            "server.files.get_directory",
            json!({"path": "gcodes", "extended": true}),
            "host-storage",
        );
    }

    fn dashboard_stats_enabled(&self) -> bool {
        self.config["styling"]["advanced_states"].as_bool() == Some(true)
    }

    fn update_dashboard_stats(&self, ui: &Moondash) {
        let enabled = self.dashboard_stats_enabled();
        if enabled && self.page == "home" {
            let german = ui.global::<I18n>().get_german();
            ui.set_dashboard_stats(stats::dashboard(&self.status, &self.host, german));
        }
        ui.set_stats_enabled(enabled);
    }

    fn request_webcams(&mut self, ui: &Moondash) {
        if self.webcams_pending || !self.online {
            return;
        }
        self.webcams_pending = self.try_call(ui, "server.webcams.list", json!({}), "webcams");
        ui.set_tool_webcam_loading(self.webcams_pending);
    }

    fn has_bed_mesh(&self) -> bool {
        self.object("configfile")["config"]
            .get("bed_mesh")
            .is_some()
    }

    fn selected_webcam(&self) -> Option<&webcam::Camera> {
        self.webcams
            .iter()
            .find(|camera| Some(camera.id.as_str()) == self.webcam_id.as_deref())
    }

    fn refresh_webcam_image(&mut self, ui: &Moondash) {
        if (
            self.page.as_str(),
            self.tab.as_str(),
            self.tool_view.as_str(),
        ) != ("settings", "tools", "camera")
        {
            return;
        }
        self.webcam_feed = self
            .selected_webcam()
            .cloned()
            .map(|camera| webcam::Feed::start(&self.runtime, self.webcam_http.clone(), camera));
        ui.set_tool_webcam_fps(-1);
        ui.set_tool_webcam_status(
            if self.webcam_feed.is_some() {
                "loading"
            } else {
                "empty"
            }
            .into(),
        );
    }

    fn update_skip_objects(&self, ui: &Moondash) {
        let objects =
            skip_objects::layout(self.object("exclude_object"), self.object("configfile"));
        let preferred = [skip_objects::CURRENT, skip_objects::SELECTABLE]
            .iter()
            .find_map(|state| objects.iter().position(|object| object.state == *state))
            .map_or(0, |index| index as i32);
        ui.set_skip_preferred(if objects.is_empty() { -1 } else { preferred });
        ui.set_skip_objects(ModelRc::new(VecModel::from(objects)));
    }

    fn close_skip_dialog(&self, ui: &Moondash) {
        if ui.get_skip_dialog_open() {
            fade_dialog_out(ui);
            ui.set_skip_dialog_open(false);
        }
    }

    fn close_mesh_view(&mut self, ui: &Moondash) {
        if self.mesh_surface.take().is_some() {
            fade_dialog_out(ui);
            ui.set_tool_mesh_3d_open(false);
            self.mesh_scene.borrow_mut().set_geometry(None);
        }
    }

    fn navigate_tool(&mut self, ui: &Moondash, view: &str) {
        if self.tool_view == view {
            return;
        }
        let direction = if capture_transition_snapshot(ui) {
            if view.is_empty() { -1 } else { 1 }
        } else {
            0
        };
        ui.set_tool_direction(direction);
        self.tool_view = view.into();
    }

    fn update_tool_panel(&self, ui: &Moondash) {
        let title = match self.tool_view.as_str() {
            "mesh" => tr(ui, "bed_mesh"),
            "pid" => tr(ui, "pid_tuning"),
            "camera" => tr(ui, "webcam"),
            _ => "",
        };
        ui.set_tool_view(self.tool_view.clone().into());
        ui.set_tool_title(title.into());

        if self.tool_view == "mesh" {
            let matrix = tools::bed_mesh_matrix(self.object("bed_mesh"));
            let mut previous = self.mesh_preview.borrow_mut();
            if matrix != *previous {
                if let Some((low, high)) = tools::mesh_range(&matrix) {
                    ui.set_tool_mesh(tools::mesh_heatmap(&matrix, (low, high)));
                    ui.set_tool_mesh_low(format!("{low:+.3} mm").into());
                    ui.set_tool_mesh_high(format!("{high:+.3} mm").into());
                } else {
                    ui.set_tool_mesh(Image::default());
                }
                *previous = matrix;
            }
        }

        let heaters = self.heater_rows(ui).collect::<Vec<_>>();
        let heater_options = heaters
            .iter()
            .map(|heater| self.heater_title(ui, heater.argument.as_str()).into())
            .collect::<Vec<_>>();
        let heater_index = heaters
            .iter()
            .position(|heater| heater.argument == self.pid_heater)
            .map_or(-1, |index| index as i32);
        set_model(&ui.get_tool_heater_options(), &heater_options, |model| {
            ui.set_tool_heater_options(model);
        });
        ui.set_tool_heater_index(heater_index);

        let webcam_options = self
            .webcams
            .iter()
            .map(|camera| camera.name.as_str().into())
            .collect::<Vec<_>>();
        let webcam_index = self
            .webcams
            .iter()
            .position(|camera| Some(camera.id.as_str()) == self.webcam_id.as_deref())
            .map_or(-1, |index| index as i32);
        ui.set_tool_webcam_options(ModelRc::new(VecModel::from(webcam_options)));
        ui.set_tool_webcam_index(webcam_index);
        ui.set_tool_pid_target(self.pid_target.clone().into());
        ui.set_tool_pid_current(
            (heater_index >= 0)
                .then(|| number(&self.object(&self.pid_heater)["temperature"]))
                .flatten()
                .map_or_else(|| "—".to_owned(), |value| format!("{value:.0}"))
                .into(),
        );
        let target_valid = tools::pid_target(&self.pid_target).is_some_and(|target| {
            target > 0 && f64::from(target) <= self.heater_limit(&self.pid_heater)
        });
        ui.set_tool_pid_ready(
            ui.get_ready()
                && !ui.get_printing()
                && !ui.get_paused()
                && heater_index >= 0
                && target_valid,
        );
        ui.set_tool_pid_running(self.pid_running);
        ui.set_tool_pid_complete(self.pid_complete);
        ui.set_tool_webcam_loading(self.webcams_pending);
    }

    fn select_pid_heater(&mut self, heater: String) {
        if self.pid_heater == heater {
            return;
        }
        let default: f64 = if heater == "heater_bed" { 60. } else { 200. };
        self.pid_target = (default.min(self.heater_limit(&heater)).floor() as u16).to_string();
        self.pid_heater = heater;
        self.pid_complete = false;
    }

    fn run_pid_calibration(&mut self, ui: &Moondash) {
        let Some(target) = tools::pid_target(&self.pid_target) else {
            ui.set_message(tr(ui, "enter_a_valid_value").into());
            return;
        };
        let valid_heater = self
            .heater_rows(ui)
            .any(|heater| heater.argument == self.pid_heater);
        let limit = self.heater_limit(&self.pid_heater);
        if !valid_heater || target == 0 || f64::from(target) > limit {
            ui.set_message(tr(ui, "enter_a_valid_value").into());
            return;
        }
        if !ui.get_ready() || ui.get_printing() || ui.get_paused() || self.pid_running {
            return;
        }

        let heater = self
            .pid_heater
            .split_once(' ')
            .map_or(self.pid_heater.as_str(), |(_, name)| name);
        if self.try_call(
            ui,
            "printer.gcode.script",
            json!({"script": format!("PID_CALIBRATE HEATER={} TARGET={target}", gcode_arg(heater))}),
            "pid-tune",
        ) {
            log::info!(target: "moondash::ui", "Requested PID calibration for {}", self.pid_heater);
            self.pid_running = true;
            self.pid_complete = false;
            self.render_rows(ui);
        }
    }

    fn call(&self, ui: &Moondash, method: &'static str, params: Value, tag: impl Into<String>) {
        self.try_call(ui, method, params, tag);
    }

    fn request_moonraker_warnings(&self) {
        let _ = self.calls.try_send(Call::new(
            "server.info",
            json!({}),
            "notification-server-info",
        ));
    }

    fn request_update_notifications(&self) {
        let _ = self.calls.try_send(Call::new(
            "machine.update.status",
            json!({"refresh": false}),
            "notification-updates",
        ));
    }

    fn try_call(
        &self,
        ui: &Moondash,
        method: &'static str,
        params: Value,
        tag: impl Into<String>,
    ) -> bool {
        self.send_call(ui, Call::new(method, params, tag))
    }

    fn send_call(&self, ui: &Moondash, call: Call) -> bool {
        let method = call.method;
        if method == "printer.gcode.script"
            && let Some(simulation) = self.afc_simulation.borrow_mut().as_mut()
            && let Some(delay) = call.params["script"]
                .as_str()
                .and_then(|script| simulation.handle(script))
        {
            log::info!(target: "moondash::ui", "AFC simulation handled {}", call.params["script"]);
            self.sim_replies.borrow_mut().push(afc::SimReply {
                due: Instant::now() + delay,
                tag: call.tag,
            });
            return true;
        }
        if let Some(simulation) = self.simulation.borrow_mut().as_mut()
            && simulation.control(method)
        {
            log::info!(target: "moondash::ui", "Print simulation handled {method}");
            if simulation.stopped {
                ui.set_message(tr(ui, "dev_simulation_stopped").into());
            }
            return true;
        }
        if !self.online {
            log::warn!(target: "moondash::moonraker", "request method={method} skipped while offline");
            ui.set_message(tr(ui, "moonraker_is_disconnected").into());
        } else if self.calls.try_send(call).is_err() {
            log::warn!(target: "moondash::moonraker", "request method={method} dropped because the request queue is unavailable");
            ui.set_message(tr(ui, "moonraker_request_queue_is_busy").into());
        } else {
            return true;
        }
        false
    }

    fn motion(&mut self, ui: &Moondash, script: impl Into<String>) {
        if ui.get_printing() || ui.get_paused() {
            return;
        }
        self.submit_control(ui, script, Vec::new());
    }

    fn submit_control(&mut self, ui: &Moondash, script: impl Into<String>, changes: Vec<Change>) {
        if !ui.get_ready() || self.motion_busy {
            return;
        }
        let call = Call::new(
            "printer.gcode.script",
            json!({"script": script.into()}),
            "motion",
        )
        .with_changes(changes);
        if self.calls.try_send(call).is_ok() {
            self.motion_busy = true;
            ui.set_motion_busy(true);
        } else {
            ui.set_message(tr(ui, "moonraker_request_queue_is_busy").into());
        }
    }

    fn script(&self, ui: &Moondash, script: impl Into<String>) {
        self.script_with_changes(ui, script, Vec::new());
    }

    fn script_with_changes(&self, ui: &Moondash, script: impl Into<String>, changes: Vec<Change>) {
        if ui.get_ready() {
            self.send_call(
                ui,
                Call::new(
                    "printer.gcode.script",
                    json!({"script": script.into()}),
                    "gcode",
                )
                .with_changes(changes),
            );
        } else {
            ui.set_message(tr(ui, "klipper_is_not_ready").into());
        }
    }

    fn event(&mut self, ui: &Moondash, event: Event) {
        match event {
            Event::Connected => {
                self.online = true;
                self.dismissed_notifications
                    .retain(|id| is_persistent_warning(id));
                ui.set_connected_once(true);
                ui.set_online(true);
                ui.set_connection("".into());
                ui.set_message("".into());
                let _ = self.calls.try_send(Call::new(
                    "server.database.get_item",
                    json!({"namespace": "moondash", "key": NOTIFICATION_DISMISSALS}),
                    "notification-dismissals",
                ));
                self.request_moonraker_warnings();
                self.request_update_notifications();
                self.refresh(ui);
            }
            Event::Disconnected(reason) => {
                ui.set_connection(connection_reason(ui, &self.endpoint.borrow(), &reason).into());
                if ui.get_power_busy() {
                    ui.set_power_busy(false);
                    ui.set_power_error(tr(ui, "power_connection_closed").into());
                }
                if self.online {
                    self.online = false;
                    self.webcams.clear();
                    self.webcam_id = None;
                    self.webcam_feed = None;
                    self.webcams_pending = false;
                    self.pid_running = false;
                    self.pid_complete = false;
                    ui.set_tool_direction(0);
                    self.tool_view.clear();
                    self.close_mesh_view(ui);
                    ui.set_tool_image(Image::default());
                    self.status.clear();
                    self.moonraker_warnings = Value::Null;
                    self.updates = Value::Null;
                    if self.update_install_active() {
                        ui.set_update_progress_error(tr(ui, "moonraker_disconnected").into());
                    }
                    self.update_request = None;
                    self.external_update = None;
                    self.external_update_application.clear();
                    self.update_restart_available = false;
                    ui.set_update_restart(false);
                    ui.set_update_error("".into());
                    self.render_updates(ui);
                    self.host = Value::Null;
                    self.resource_history_totals = Value::Null;
                    self.resource_history_jobs.clear();
                    self.resource_history_expected = None;
                    self.resource_history_pages = resources::HistoryPages::default();
                    self.resource_history_checked = None;
                    self.resource_history_loaded = false;
                    self.resource_history_partial = false;
                    self.resource_history_loading = false;
                    self.resource_history_unavailable = true;
                    self.resource_history_stale = false;
                    self.file_listing = Value::Null;
                    self.file_history = Value::Null;
                    self.file_history_checked = None;
                    ui.set_file_loading(false);
                    self.queue = Value::Null;
                    self.requested_files.clear();
                    self.file_details.clear();
                    self.file_previews.clear();
                    self.motion_busy = false;
                    ui.set_motion_busy(false);
                    self.update_jobs(ui);
                    self.set_status(ui, Map::new());
                }
                self.online = false;
                if ui.get_file_busy() {
                    ui.set_file_busy(false);
                    let message = tr(ui, "moonraker_disconnected");
                    ui.set_dialog_detail(message.into());
                    ui.set_folder_picker_error(message.into());
                }
                if ui.get_printer_setting_busy() {
                    ui.set_printer_setting_busy(false);
                    ui.set_dialog_detail(tr(ui, "moonraker_disconnected").into());
                }
                ui.set_folder_picker_loading(false);
                ui.set_file_dialog_loading(false);
                ui.set_online(false);
                ui.set_ready(false);
                self.update_notifications(ui);
            }
            Event::Status(status) => self.set_status(ui, status),
            Event::Reply(tag, result) => self.reply(ui, &tag, result),
            Event::Notification(method, value) => match method.as_str() {
                "notify_filelist_changed" if self.page == "files" => {
                    self.requested_files.clear();
                    self.file_details.clear();
                    self.file_previews.clear();
                    self.refresh(ui);
                }
                "notify_job_queue_changed" => {
                    self.queue = value;
                    if self.page == "home" || self.page == "tune" && self.tab == "queue" {
                        self.call(ui, "server.job_queue.status", json!({}), "queue");
                    }
                }
                "notify_proc_stat_update"
                    if self.page == "debug"
                        || self.page == "home" && self.dashboard_stats_enabled()
                        || (self.page.as_str(), self.tab.as_str()) == ("settings", "network") =>
                {
                    if let Value::Object(stats) = value {
                        if let Some(cached) = self.host["stats"].as_object_mut() {
                            cached.extend(stats);
                        } else {
                            self.host["stats"] = Value::Object(stats);
                        }
                        self.update_dashboard_stats(ui);
                        if self.tab == "network" {
                            self.update_network_models(ui);
                        }
                        self.dev_dirty = true;
                    }
                }
                "notify_update_response" => self.update_event(ui, &value),
                "notify_update_refreshed"
                    if value["version_info"].is_object()
                        && self.update_request != Some(UpdateRequest::Install) =>
                {
                    self.set_updates(ui, value);
                }
                "notify_gcode_response"
                    if value.as_str().is_some_and(|text| text.starts_with("!!")) =>
                {
                    ui.set_message(value.as_str().unwrap_or_default().into());
                }
                _ => {}
            },
        }
    }

    fn set_status(&mut self, ui: &Moondash, mut status: Map<String, Value>) {
        let print_simulation = self.simulation.borrow().is_some();
        let afc_simulation = self.afc_simulation.borrow().is_some();
        if print_simulation || afc_simulation {
            self.real_status = status.clone();
        }
        if let Some(simulation) = self.simulation.borrow_mut().as_mut() {
            simulation.patch(&mut status);
        }
        if let Some(simulation) = self.afc_simulation.borrow_mut().as_mut() {
            simulation.patch(&mut status);
            simulation.changed = false;
        }
        for (object, label) in [("webhooks", "Klipper"), ("print_stats", "print")] {
            let previous = self
                .status
                .get(object)
                .and_then(|value| value["state"].as_str());
            let next = status.get(object).and_then(|value| value["state"].as_str());
            if previous != next {
                let value = match next {
                    Some(
                        value @ ("ready" | "startup" | "shutdown" | "error" | "disconnected"
                        | "printing" | "paused" | "pausing" | "resuming" | "complete"
                        | "cancelled" | "cancelling" | "standby"),
                    ) => value,
                    Some(_) => "unknown",
                    None => "unavailable",
                };
                log::info!(target: "moondash::printer", "{label} state={value}");
            }
        }
        self.status = status;
        if ui.get_dialog_mode() == "temperature" {
            self.update_temperature_dialog(ui, &self.dialog.argument);
        }
        if ui.get_dialog_mode() == "fan"
            && let Some(speed) = number(&self.object(&self.dialog.argument)["speed"])
        {
            ui.set_fan_target((speed * 100.).round().clamp(0., 100.) as i32);
        }
        if ui.get_dialog_mode() == "speed"
            && self.edited_speed_percent.is_none()
            && let Some(percent) = self.speed_percent()
        {
            ui.set_speed_target(percent);
        }
        let webhooks = self.object("webhooks");
        let klippy = webhooks["state"].as_str().unwrap_or("connecting");
        ui.set_klipper_state(klippy.into());
        ui.set_ready(self.online && klippy == "ready");
        let stats = self.object("print_stats");
        let state = stats["state"].as_str().unwrap_or("standby");
        let filename = stats["filename"].as_str().unwrap_or_default().to_owned();
        let fraction = number(&self.object("display_status")["progress"])
            .filter(|progress| *progress > 0.)
            .or_else(|| number(&self.object("virtual_sdcard")["progress"]))
            .unwrap_or(0.)
            .clamp(0., 1.);
        let show_name = filename.rsplit('/').next().unwrap_or_default();
        ui.set_print_name(if show_name.to_ascii_lowercase().ends_with(".gcode") {
            show_name[..show_name.len() - ".gcode".len()].into()
        } else {
            show_name.into()
        });
        ui.set_display_message(
            self.object("display_status")["message"]
                .as_str()
                .unwrap_or_default()
                .trim()
                .into(),
        );
        ui.set_printing(matches!(state, "printing" | "resuming" | "pausing"));
        ui.set_paused(state == "paused");
        ui.set_update_print_blocked(matches!(
            state,
            "printing" | "paused" | "pausing" | "resuming" | "cancelling"
        ));
        ui.set_finished(matches!(state, "complete" | "cancelled"));
        ui.set_can_skip(!array(&self.object("exclude_object")["objects"]).is_empty());
        if ui.get_skip_dialog_open() {
            self.update_skip_objects(ui);
        }
        let has_afc = self.status.contains_key("AFC");
        if ui.get_has_afc() != has_afc {
            ui.set_has_afc(has_afc);
            self.update_page_tabs(ui);
        }
        let homed = self.object("toolhead")["homed_axes"]
            .as_str()
            .unwrap_or_default();
        ui.set_x_homed(homed.contains('x'));
        ui.set_y_homed(homed.contains('y'));
        ui.set_z_homed(homed.contains('z'));
        ui.set_has_tilt(self.status.contains_key("z_tilt"));
        ui.set_has_qgl(
            self.status.contains_key("quad_gantry_level")
                || self.status.contains_key("gcode_macro QGL")
                || self.status.contains_key("gcode_macro QUAD_GANTRY_LEVEL"),
        );
        let gcode = self.object("gcode_move");
        let tool = self.object("toolhead")["extruder"]
            .as_str()
            .unwrap_or("extruder");
        ui.set_flow(
            format!(
                "{:.0}",
                number(&gcode["extrude_factor"]).unwrap_or(1.) * 100.
            )
            .into(),
        );
        ui.set_advance(
            format!(
                "{:.3}",
                number(&self.object(tool)["pressure_advance"]).unwrap_or(0.)
            )
            .into(),
        );
        ui.set_smooth(
            format!(
                "{:.3}",
                number(&self.object(tool)["smooth_time"])
                    .or_else(|| number(&self.object(tool)["pressure_advance_smooth_time"]))
                    .unwrap_or(0.04)
            )
            .into(),
        );
        // Reset targets for the print options page: the values from printer.cfg.
        let tool_settings = &self.object("configfile")["settings"][tool];
        ui.set_advance_default(
            format!(
                "{:.3}",
                number(&tool_settings["pressure_advance"]).unwrap_or(0.)
            )
            .into(),
        );
        ui.set_smooth_default(
            format!(
                "{:.3}",
                number(&tool_settings["pressure_advance_smooth_time"]).unwrap_or(0.04)
            )
            .into(),
        );
        ui.set_z_offset(format!("{:.3}", number(&gcode["homing_origin"][2]).unwrap_or(0.)).into());
        ui.set_progress(fraction as f32);
        ui.set_layers(
            match (
                stats["info"]["current_layer"].as_u64(),
                stats["info"]["total_layer"].as_u64(),
            ) {
                (Some(current), Some(total)) => format!("{current}/{total}").into(),
                _ => "—".into(),
            },
        );
        let elapsed = number(&stats["print_duration"]).unwrap_or_default();
        ui.set_remaining(if fraction > 0. && elapsed > 0. {
            duration(elapsed / fraction - elapsed).into()
        } else {
            "—".into()
        });

        if self.filename != filename {
            self.filename = filename;
            ui.set_preview(Image::default());
            if !self.filename.is_empty() {
                self.call(
                    ui,
                    "server.files.metadata",
                    json!({"filename": self.filename}),
                    format!("preview:{}", self.filename),
                );
            }
        }
        // The simulated file doesn't exist on the printer; show the logo as its thumbnail.
        if self.simulation.borrow().is_some() && ui.get_preview().size().width == 0 {
            ui.set_preview(ui.get_logo());
        }
        self.update_shortcuts(ui);
        self.update_notifications(ui);
        self.update_afc(ui);
        self.dev_dirty = true;
        if (self.page == "tune" && self.tab == "objects")
            || (self.page == "settings" && self.tab == "tools")
        {
            self.render_rows(ui);
        }
        if self.page == "settings" && self.tab == "host" {
            if self.online {
                self.update_resource_mcus(ui);
            } else {
                self.update_resources(ui);
            }
        }
    }

    fn set_updates(&mut self, ui: &Moondash, updates: Value) {
        self.updates = updates;
        self.update_notifications(ui);
        self.render_updates(ui);
    }

    fn update_services(&self) -> impl Iterator<Item = (&str, &Value)> {
        self.updates["version_info"]
            .as_object()
            .into_iter()
            .flatten()
            .map(|(key, service)| (key.as_str(), service))
    }

    fn render_updates(&self, ui: &Moondash) {
        let mut services: Vec<_> = self
            .update_services()
            .map(|(key, service)| {
                let available = updates::available(service);
                let system = updates::is_system(service);
                UpdateService {
                    key: key.into(),
                    name: updates::name(key, service).into(),
                    current: if system {
                        tr(ui, "update_package_count")
                            .replace(
                                "{count}",
                                &service["package_count"]
                                    .as_u64()
                                    .unwrap_or_default()
                                    .to_string(),
                            )
                            .into()
                    } else {
                        updates::current_version(service).into()
                    },
                    remote: if available && !system {
                        updates::remote_version(service).into()
                    } else {
                        "".into()
                    },
                    available,
                    dirty: updates::dirty(service),
                    valid: service["is_valid"].as_bool() != Some(false),
                    has_info: updates::packages(service).next().is_some()
                        || updates::warnings(service).next().is_some()
                        || updates::text(service, "last_error").is_some(),
                }
            })
            .collect();
        services.sort_by_cached_key(|service| service.name.as_str().to_lowercase());
        let count = services.iter().filter(|service| service.available).count();
        let title = match count {
            0 => tr(ui, "update_no_available").to_owned(),
            1 => tr(ui, "1_update_available").to_owned(),
            count => tr(ui, "count_updates_available").replace("{count}", &count.to_string()),
        };
        set_model(&ui.get_update_services(), &services, |model| {
            ui.set_update_services(model)
        });
        ui.set_update_title(title.into());
        ui.set_update_count(count as i32);
        ui.set_update_can_all(
            self.update_services()
                .any(|(_, service)| updates::installable(service)),
        );
        ui.set_update_loading(self.update_request == Some(UpdateRequest::Status));
        ui.set_update_refreshing(self.update_request == Some(UpdateRequest::Refresh));
        ui.set_update_busy(
            self.update_request.is_some()
                || self.external_update.is_some()
                || self.updates["busy"].as_bool() == Some(true),
        );
        if self.update_request != Some(UpdateRequest::Install) {
            ui.set_update_installing(
                if self.external_update.is_some() {
                    if self.external_update_application.is_empty() {
                        "external"
                    } else {
                        &self.external_update_application
                    }
                } else {
                    ""
                }
                .into(),
            );
        }
    }

    fn request_updates(&mut self, ui: &Moondash, request: UpdateRequest) {
        if !self.online || self.update_request.is_some() {
            return;
        }
        let (method, tag) = match request {
            UpdateRequest::Status => ("machine.update.status", "updates"),
            UpdateRequest::Refresh if !ui.get_update_busy() => {
                ("machine.update.refresh", "updates-refreshed")
            }
            _ => return,
        };
        if self.try_call(ui, method, json!({}), tag) {
            ui.set_update_error("".into());
            self.update_request = Some(request);
            self.render_updates(ui);
        }
    }

    /// Details of one service; with `confirm` it asks to install the update instead,
    /// showing the same details without the warnings.
    fn show_update_info(&self, ui: &Moondash, key: &str, confirm: bool) {
        let Some(service) = self.updates["version_info"].get(key) else {
            return;
        };
        let mut seen_warnings = HashSet::new();
        let error = updates::text(service, "last_error").unwrap_or_default();
        let warnings = updates::warnings(service)
            .filter(|_| !confirm)
            .filter(|warning| *warning != error && seen_warnings.insert(*warning))
            .map(Into::into)
            .collect::<Vec<SharedString>>();
        let packages = updates::packages(service)
            .map(Into::into)
            .collect::<Vec<SharedString>>();
        let system = updates::is_system(service);
        let available = updates::available(service);
        ui.set_update_details(UpdateDetails {
            key: key.into(),
            name: updates::name(key, service).into(),
            system,
            available,
            dirty: updates::dirty(service),
            valid: service["is_valid"].as_bool() != Some(false),
            current: updates::current_version(service).into(),
            remote: if available {
                updates::remote_version(service).into()
            } else {
                "".into()
            },
            warnings: ModelRc::new(VecModel::from(warnings)),
            packages: ModelRc::new(VecModel::from(packages)),
            error: error.into(),
        });
        ui.set_update_dialog(if confirm { "confirm" } else { "info" }.into());
    }

    fn can_install_update(&self, ui: &Moondash, all: bool, key: &str) -> bool {
        self.online
            && !ui.get_update_busy()
            && !ui.get_update_print_blocked()
            && if all {
                self.update_services()
                    .any(|(_, service)| updates::installable(service))
            } else {
                self.updates["version_info"]
                    .get(key)
                    .is_some_and(updates::installable)
            }
    }

    fn update_install_active(&self) -> bool {
        self.update_request == Some(UpdateRequest::Install) || self.external_update.is_some()
    }

    fn begin_update_progress(
        &mut self,
        ui: &Moondash,
        installing: &str,
        application: &str,
        restart_available: bool,
    ) {
        self.update_failed = false;
        self.update_restart_available = restart_available;
        self.update_log = Rc::new(VecModel::default());
        ui.set_update_installing(installing.into());
        ui.set_update_error("".into());
        ui.set_update_progress_error("".into());
        ui.set_update_restart(false);
        ui.set_update_application(application.into());
        ui.set_update_dialog_messages(self.update_log.clone().into());
        ui.set_update_dialog("progress".into());
    }

    fn update_application_restarts(&self, application: &str) -> bool {
        self.update_services().any(|(key, service)| {
            updates::includes_moondash(service)
                && (key.eq_ignore_ascii_case(application)
                    || updates::name(key, service).eq_ignore_ascii_case(application))
        })
    }

    fn append_update_event(&mut self, ui: &Moondash, event: &Value) {
        if let Some(application) = updates::text(event, "application") {
            ui.set_update_application(application.into());
            if self.external_update.is_some() {
                self.external_update_application = application.to_owned();
            }
        }
        if let Some(message) = updates::text(event, "message") {
            let normalized = message.trim_start().to_ascii_lowercase();
            self.update_failed |=
                normalized.starts_with("error ") || normalized.starts_with("error:");
            if self.update_log.row_count() == 250 {
                self.update_log.remove(0);
            }
            self.update_log.push(message.into());
        }
    }

    fn install_update(&mut self, ui: &Moondash, all: bool, key: &str) {
        if !self.can_install_update(ui, all, key) {
            return;
        }
        let service = &self.updates["version_info"][key];
        let (method, params) = if all {
            ("machine.update.full", json!({}))
        } else {
            (
                "machine.update.upgrade",
                json!({"name": updates::name(key, service)}),
            )
        };
        if !self.try_call(ui, method, params, "update-finished") {
            return;
        }
        self.update_request = Some(UpdateRequest::Install);
        let restart_available = if all {
            self.update_services()
                .any(|(_, service)| updates::includes_moondash(service))
        } else {
            updates::includes_moondash(service)
        };
        self.begin_update_progress(ui, if all { "*" } else { key }, "", restart_available);
        self.render_updates(ui);
    }

    fn update_event(&mut self, ui: &Moondash, event: &Value) {
        if self.update_request == Some(UpdateRequest::Install) {
            self.append_update_event(ui, event);
            return;
        }

        let complete = event["complete"].as_bool() == Some(true);
        if let Some(proc_id) = self.external_update {
            if event["proc_id"].as_u64() != Some(proc_id) {
                return;
            }
            self.append_update_event(ui, event);
            if complete {
                self.external_update = None;
                self.external_update_application.clear();
                if self.update_failed {
                    ui.set_update_progress_error(tr(ui, "update_failed").into());
                } else {
                    self.update_log.push(tr(ui, "update_completed").into());
                    ui.set_update_restart(self.update_restart_available);
                }
                self.update_restart_available = false;
                self.render_updates(ui);
                self.request_update_notifications();
            }
            return;
        }

        if complete {
            self.request_update_notifications();
            return;
        }

        let Some(proc_id) = event["proc_id"].as_u64() else {
            return;
        };
        let application = updates::text(event, "application").unwrap_or("external");
        self.external_update = Some(proc_id);
        self.external_update_application = application.to_owned();
        let restart_available = self.update_application_restarts(application);
        self.begin_update_progress(ui, application, application, restart_available);
        self.append_update_event(ui, event);
        self.render_updates(ui);
    }

    fn update_reply(
        &mut self,
        ui: &Moondash,
        request: UpdateRequest,
        result: Result<Value, String>,
    ) {
        if self.update_request != Some(request) {
            return;
        }
        self.update_request = None;
        if request == UpdateRequest::Install {
            let error = result.err().or_else(|| {
                self.update_failed
                    .then(|| tr(ui, "update_failed").to_owned())
            });
            if let Some(error) = error {
                ui.set_update_progress_error(error.into());
            } else {
                self.update_log.push(tr(ui, "update_completed").into());
                ui.set_update_restart(self.update_restart_available);
            }
            self.update_restart_available = false;
            self.render_updates(ui);
            self.request_updates(ui, UpdateRequest::Status);
        } else {
            match result {
                Ok(updates) => self.set_updates(ui, updates),
                Err(error) => {
                    ui.set_update_error(error.into());
                    self.render_updates(ui);
                }
            }
        }
    }

    fn update_notifications(&self, ui: &Moondash) {
        use crate::NotificationLevel::{Error, Info, Success, Warning};

        let mut rows = Vec::new();
        let mut push = |id: String, entry, icon, level| {
            if !self.dismissed_notifications.contains(&id) {
                rows.push(Notification {
                    id: id.into(),
                    level,
                    entry: Row {
                        icon: icons::glyph(icon),
                        ..entry
                    },
                });
            }
        };

        for sample in &self.test_notifications {
            let detail = tr(ui, sample.key);
            let entry = match sample.button {
                Some(button) => row(
                    sample.title,
                    detail,
                    "dismiss-notification",
                    sample.key,
                    tr(ui, button),
                ),
                None => info(sample.title, detail),
            };
            push(sample.key.into(), entry, sample.icon, sample.level);
        }

        if !self.online {
            let reason = ui.get_connection();
            let (detail, icon, level) = if reason.is_empty() {
                (tr(ui, "connecting_to_moonraker"), "information", Info)
            } else {
                (reason.as_str(), "alert-circle", Warning)
            };
            push(
                "moonraker-connection".into(),
                row(
                    "Moonraker",
                    detail,
                    "reconnect-moonraker",
                    "",
                    tr(ui, "reconnect"),
                ),
                icon,
                level,
            );
        } else {
            for message in warning_messages(&self.moonraker_warnings) {
                push(
                    format!("moonraker-warning/{message}"),
                    info("Moonraker", message),
                    "alert-circle",
                    Warning,
                );
            }

            let webhooks = self.object("webhooks");
            let state = webhooks["state"].as_str().unwrap_or("startup");
            let print_stats = self.object("print_stats");
            let message = klipper_message(&webhooks["state_message"])
                .or_else(|| klipper_message(&print_stats["message"]));
            if state != "ready" || message.is_some() {
                let (title, fallback, icon, level) = match state {
                    "error" => (
                        tr(ui, "klipper_error"),
                        tr(ui, "klipper_reported_an_error"),
                        "close-circle",
                        Error,
                    ),
                    "shutdown" => (
                        tr(ui, "klipper_shutdown"),
                        tr(ui, "klipper_has_shut_down"),
                        "close-circle",
                        Error,
                    ),
                    "disconnected" => (
                        "Klipper",
                        tr(ui, "klipper_is_disconnected"),
                        "alert-circle",
                        Warning,
                    ),
                    "ready" => match print_stats["state"].as_str() {
                        Some("error") => ("Klipper", "", "close-circle", Error),
                        Some("complete") => ("Klipper", "", "check-circle", Success),
                        Some("cancelled") => ("Klipper", "", "alert-circle", Warning),
                        _ => ("Klipper", "", "information", Info),
                    },
                    _ => (
                        tr(ui, "klipper_starting"),
                        tr(ui, "klipper_is_starting_up"),
                        "information",
                        Info,
                    ),
                };
                let mut entry = info(title, message.unwrap_or(fallback));
                if !ui.get_printing() && !ui.get_paused() {
                    entry.action = "restart-klipper".into();
                    entry.button = tr(ui, "restart").into();
                    entry = alternate(entry, "restart-firmware", tr(ui, "firmware_restart"));
                }
                push(
                    format!("klipper-status/{state}/{}", message.unwrap_or_default()),
                    entry,
                    icon,
                    level,
                );
            }
            for warning_message in warning_messages(&self.object("configfile")["warnings"]) {
                if Some(warning_message) != message {
                    push(
                        format!("klipper-warning/{warning_message}"),
                        info(tr(ui, "klipper_warning"), warning_message),
                        "alert-circle",
                        Warning,
                    );
                }
            }

            if let Some((message, level)) = afc_notification(self.object("AFC")) {
                push(
                    format!("afc/{message}"),
                    row("AFC", message, "afc-reset", "", tr(ui, "clear")),
                    match level {
                        Success => "check-circle",
                        Info => "information",
                        Warning | Error => "alert-circle",
                    },
                    level,
                );
            }
            let count = self.updates["version_info"]
                .as_object()
                .into_iter()
                .flat_map(|components| components.values())
                .filter(|component| updates::available(component) && !updates::dirty(component))
                .count();
            if count > 0 {
                push(
                    format!("updates/{count}"),
                    row(
                        tr(ui, "updates"),
                        if count == 1 {
                            tr(ui, "1_update_available").to_owned()
                        } else {
                            tr(ui, "count_updates_available").replace("{count}", &count.to_string())
                        },
                        "show-updates",
                        "",
                        tr(ui, "settings"),
                    ),
                    "update",
                    Info,
                );
            }
        }

        let previous_model = ui.get_notifications();
        let previous = (0..previous_model.row_count())
            .filter_map(|index| previous_model.row_data(index))
            .collect::<Vec<_>>();
        for entry in changed_notification_entries(&previous, &rows) {
            entry.record();
        }
        set_model(&previous_model, &rows, |model| ui.set_notifications(model));
    }

    fn dismiss_notification(&mut self, ui: &Moondash, id: &str) {
        let notifications = ui.get_notifications();
        let dismissed = (0..notifications.row_count())
            .filter_map(|index| notifications.row_data(index))
            .find(|notification| notification.id.as_str() == id)
            .map(|notification| NotificationLogEntry::from_notification(&notification));
        if let Some(index) = self
            .test_notifications
            .iter()
            .position(|sample| sample.key == id)
        {
            if let Some(entry) = &dismissed {
                entry.record_dismissal();
            }
            self.test_notifications.remove(index);
            self.update_notifications(ui);
            return;
        }
        if !self.dismissed_notifications.insert(id.to_owned()) {
            return;
        }
        if let Some(entry) = &dismissed {
            entry.record_dismissal();
        }
        self.update_notifications(ui);
        if self.online && is_persistent_warning(id) {
            self.call(
                ui,
                "server.database.post_item",
                json!({"namespace": "moondash", "key": [NOTIFICATION_DISMISSALS, id], "value": true}),
                "notification-dismissal-save",
            );
        }
    }

    fn object(&self, key: &str) -> &Value {
        self.status.get(key).unwrap_or(&Value::Null)
    }

    fn heater_rows<'a>(&'a self, ui: &'a Moondash) -> impl Iterator<Item = Row> + 'a {
        self.status
            .iter()
            .filter(|(name, _)| listed_heater(name))
            .filter_map(move |(name, data)| {
                let current = number(&data["temperature"])?;
                let target = number(&data["target"]).unwrap_or_default();
                Some(row(
                    format!("{name}  {current:.0}°C"),
                    tr(ui, "heater_target").replace("{temperature}", &format!("{target:.0}")),
                    "heater",
                    name,
                    tr(ui, "set"),
                ))
            })
    }

    fn heater_title(&self, ui: &Moondash, name: &str) -> String {
        match name {
            "heater_bed" => tr(ui, "heater_bed").to_owned(),
            "extruder" => tr(ui, "extruder").to_owned(),
            _ => name
                .strip_prefix("heater_generic ")
                .or_else(|| name.strip_prefix("extruder "))
                .unwrap_or(name)
                .to_owned(),
        }
    }

    fn set_network_status(&mut self, ui: &Moondash, status: Value) {
        if self.network_status != status {
            self.network_status = status;
            self.update_shortcuts(ui);
        }
    }

    /// Status shown by the network button: the dev page's simulation or the real one.
    fn shown_network_status(&self) -> Value {
        match self.network_sim.as_str() {
            "" => self.network_status.clone(),
            "unavailable" => Value::Null,
            "offline" => json!({"ethernetConnected": false, "wifiConnected": false}),
            "ethernet" => json!({"ethernetConnected": true, "wifiConnected": false}),
            wifi => json!({
                "ethernetConnected": false,
                "wifiConnected": true,
                "ssid": "Moondash",
                "signalPercent": wifi.strip_prefix("wifi-").and_then(|signal| signal.parse::<u8>().ok()),
            }),
        }
    }

    /// Shortcut bar button: ethernet when wired, otherwise Wi-Fi with its signal
    /// strength; hidden while the status is unknown (e.g. no NetworkManager).
    fn network_button(&self, ui: &Moondash, ink: slint::Color) -> Option<Row> {
        let status = self.shown_network_status();
        if !status.is_object() {
            return None;
        }
        let (title, icon, tone) = if status["ethernetConnected"].as_bool() == Some(true) {
            ("LAN".to_owned(), "ethernet", ink)
        } else if status["wifiConnected"].as_bool() == Some(true) {
            let signal = status["signalPercent"].as_u64();
            let icon = match signal {
                Some(80..) => "wifi-strength-4",
                Some(60..=79) => "wifi-strength-3",
                Some(40..=59) => "wifi-strength-2",
                Some(20..=39) => "wifi-strength-1",
                _ => "wifi-strength-outline",
            };
            let title = signal.map_or_else(|| "Wi-Fi".to_owned(), |signal| format!("{signal}%"));
            (title, icon, ink)
        } else {
            (
                tr(ui, "network_offline").to_owned(),
                "wifi-strength-off-outline",
                rgb(0xcf6679),
            )
        };
        let mut button = row(title, "", "open-network", "", tr(ui, "network"));
        button.icon = icons::glyph(icon);
        button.tone = tone;
        Some(button)
    }

    fn update_shortcuts(&self, ui: &Moondash) {
        let ink = if ui.get_dark() {
            slint::Color::from_rgb_u8(255, 255, 255)
        } else {
            slint::Color::from_rgb_u8(25, 25, 25)
        };
        let heater = |name: &str, caption: &str, icon: &str| {
            let current = number(&self.object(name)["temperature"]);
            let target = number(&self.object(name)["target"]).unwrap_or_default();
            let mut entry = row(
                caption,
                current
                    .map(|temp| format!("{temp:.0}°C"))
                    .unwrap_or_else(|| "--°C".into()),
                "heater",
                name,
                tr(ui, "set"),
            );
            entry.icon = icons::glyph(icon);
            entry.tone = match current {
                Some(temp) if target > 0. && temp < target - 5. => rgb(0xcf6679),
                Some(temp) if target > 0. && temp > target + 5. => rgb(0x2196f3),
                _ => ink,
            };
            entry
        };
        let tool = self.object("toolhead")["extruder"]
            .as_str()
            .unwrap_or("extruder");
        let bed = tr(ui, "heater_bed");
        let mut controls = Vec::new();
        if tools::public_device(tool) {
            controls.push(heater(tool, tr(ui, "extruder"), "printer-3d-nozzle-heat"));
        }
        controls.push(heater("heater_bed", bed, "radiator"));
        let mut shortcuts = controls.clone();
        for control in &mut shortcuts {
            control.title = control.detail.clone();
        }
        for key in self.status.keys().filter(|name| {
            name.as_str() != "heater_bed" && name.as_str() != tool && listed_heater(name)
        }) {
            let name = key
                .split_once(' ')
                .map_or(key.as_str(), |(_, suffix)| suffix);
            controls.push(heater(key, name, "thermometer"));
        }
        let first_fan = controls.len();
        for (key, data) in &self.status {
            if !tools::public_device(key) {
                continue;
            }
            let (name, action) = if key == "fan" {
                (tr(ui, "part_fan"), "fan")
            } else if let Some((kind, name)) = key.split_once(' ') {
                match kind {
                    "fan_generic" => (name, "fan"),
                    "temperature_fan" => (name, "temperature-fan"),
                    "heater_fan" | "controller_fan" => (name, ""),
                    _ => continue,
                }
            } else {
                continue;
            };
            let speed = number(&data["speed"]);
            let rpm = number(&data["rpm"]);
            let Some(detail) = speed
                .map(|speed| format!("{:.0}%", speed * 100.))
                .or_else(|| rpm.map(|rpm| if rpm > 0. { "100%" } else { "0%" }.to_owned()))
            else {
                continue;
            };
            let mut entry = row(name, detail, action, key, tr(ui, "set"));
            entry.active = speed.is_some_and(|speed| speed > 0.) || rpm.is_some_and(|rpm| rpm > 0.);
            entry.icon = icons::glyph("fan");
            entry.tone = ink;
            controls.push(entry);
        }
        controls[first_fan..].sort_by_key(|fan| fan.action.is_empty());
        let factor = number(&self.object("gcode_move")["speed_factor"]);
        let mut speed = row(
            factor
                .map(|speed| format!("{:.0}%", speed * 100.))
                .unwrap_or_else(|| "--".into()),
            "",
            "speed",
            "",
            tr(ui, "set"),
        );
        speed.icon = icons::glyph(match factor {
            Some(speed) if speed < 1. => "speedometer-slow",
            Some(speed) if speed > 1. => "speedometer",
            _ => "speedometer-medium",
        });
        speed.tone = ink;
        // AFC lanes are shown below these as the AFC strip, like the Tauri shortcut bar.
        shortcuts.push(speed);
        if let Some(network) = self.network_button(ui, ink) {
            shortcuts.push(network);
        }

        let macros: Vec<_> = array(&self.config["shortcutbuttons"])
            .iter()
            .take(3)
            .filter_map(|item| {
                let name = item["name"].as_str()?;
                let mut button = row(name, "", "shortcut", name, tr(ui, "run"));
                button.active = shortcut_active(&self.status, item);
                button.icon = icons::glyph(item["icon"].as_str().unwrap_or_default());
                if button.icon.is_empty() {
                    button.icon = icons::glyph("flash");
                }
                Some(button)
            })
            .collect();

        let mut sensors: Vec<_> = self
            .status
            .iter()
            .filter_map(|(key, data)| {
                let name = filament_sensor_name(key)?;
                Some(FilamentSensor {
                    key: key.as_str().into(),
                    name: name.replace('_', " ").into(),
                    enabled: filament_sensor_enabled(data),
                    detected: data["filament_detected"]
                        .as_bool()
                        .or_else(|| data["detected"].as_bool())
                        .or_else(|| data["state"].as_bool())
                        .unwrap_or_default(),
                })
            })
            .collect();
        sensors.sort_by_cached_key(|sensor| sensor.name.to_lowercase());
        set_model(&ui.get_shortcuts(), &shortcuts, |model| {
            ui.set_shortcuts(model)
        });
        set_model(&ui.get_motion_controls(), &controls, |model| {
            ui.set_motion_controls(model)
        });
        set_model(&ui.get_sensors(), &sensors, |model| ui.set_sensors(model));
        set_model(&ui.get_macros(), &macros, |model| ui.set_macros(model));
        self.update_dashboard_stats(ui);
    }

    fn update_jobs(&self, ui: &Moondash) {
        let jobs: Vec<Row> = array(&self.queue["queued_jobs"])
            .iter()
            .filter_map(|job| {
                let name = job["filename"].as_str()?;
                Some(row(name, "", "show-queue", "", ""))
            })
            .collect();
        set_model(&ui.get_jobs(), &jobs, |model| ui.set_jobs(model));
    }

    fn load_visible_file_details(&mut self, ui: &Moondash) {
        use slint::Model;
        let capacity = (ui.get_file_rows() * ui.get_file_columns()).max(1) as usize;
        let rows = ui.get_rows();
        let last_page = rows.row_count().saturating_sub(1) / capacity;
        if ui.get_file_page() as usize > last_page {
            ui.set_file_page(last_page as i32);
        }
        let start = ui.get_file_page() as usize * capacity;
        for index in start..(start + capacity).min(rows.row_count()) {
            let Some(entry) = rows.row_data(index) else {
                continue;
            };
            if entry.action != "file" || self.requested_files.contains(entry.argument.as_str()) {
                continue;
            }
            let path = entry.argument.to_string();
            if self
                .calls
                .try_send(Call::new(
                    "server.files.metadata",
                    json!({"filename": path}),
                    format!("card:{path}"),
                ))
                .is_err()
            {
                break;
            }
            self.requested_files.insert(path);
        }
    }
}

fn tr<'a>(ui: &Moondash, key: &'a str) -> &'a str {
    locale::text(key, ui.global::<I18n>().get_german())
}

fn row(
    title: impl Into<slint::SharedString>,
    detail: impl Into<slint::SharedString>,
    action: &str,
    argument: &str,
    button: &str,
) -> Row {
    Row {
        title: title.into(),
        detail: detail.into(),
        action: action.into(),
        argument: argument.into(),
        button: button.into(),
        ..Default::default()
    }
}

fn info(title: impl Into<slint::SharedString>, detail: impl Into<slint::SharedString>) -> Row {
    row(title, detail, "", "", "")
}

fn alternate(mut row: Row, action: &str, button: &str) -> Row {
    row.alternate = action.into();
    row.alternate_button = button.into();
    row
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct NotificationLogEntry {
    source: String,
    severity: &'static str,
    title: String,
    detail: String,
}

impl NotificationLogEntry {
    fn from_notification(notification: &Notification) -> Self {
        use crate::NotificationLevel::{Error, Info, Success, Warning};

        let id = notification.id.as_str();
        let severity = match notification.level {
            Error => "error",
            Warning => "warning",
            Success => "success",
            Info => "info",
        };
        Self {
            source: id.split('/').next().unwrap_or(id).to_owned(),
            severity,
            title: notification.entry.title.to_string(),
            detail: notification.entry.detail.to_string(),
        }
    }

    fn message(&self) -> String {
        if self.detail.is_empty() {
            format!("[{}] {}: {}", self.severity, self.source, self.title)
        } else {
            format!(
                "[{}] {}: {} — {}",
                self.severity, self.source, self.title, self.detail
            )
        }
    }

    fn record(&self) {
        let message = self.message();
        match self.severity {
            "error" => log::error!(target: "moondash::notifications", "{message}"),
            "warning" => log::warn!(target: "moondash::notifications", "{message}"),
            _ => log::info!(target: "moondash::notifications", "{message}"),
        }
    }

    fn record_dismissal(&self) {
        log::info!(
            target: "moondash::notifications",
            "dismissed {}",
            self.message()
        );
    }
}

fn changed_notification_entries(
    previous: &[Notification],
    current: &[Notification],
) -> Vec<NotificationLogEntry> {
    let previous = previous
        .iter()
        .map(|notification| {
            (
                notification.id.to_string(),
                NotificationLogEntry::from_notification(notification),
            )
        })
        .collect::<HashMap<_, _>>();

    current
        .iter()
        .filter_map(|notification| {
            let entry = NotificationLogEntry::from_notification(notification);
            (previous.get(notification.id.as_str()) != Some(&entry)).then_some(entry)
        })
        .collect()
}

fn set_model<T: Clone + PartialEq + 'static>(
    previous: &ModelRc<T>,
    next: &[T],
    replace: impl FnOnce(ModelRc<T>),
) {
    if let Some(model) = previous.as_any().downcast_ref::<VecModel<T>>()
        && model.row_count() == next.len()
    {
        for (index, row) in next.iter().enumerate() {
            if model.row_data(index).as_ref() != Some(row) {
                model.set_row_data(index, row.clone());
            }
        }
    } else {
        replace(ModelRc::new(VecModel::from(next.to_vec())));
    }
}

fn update_card_row(
    current: &ModelRc<Row>,
    path: &str,
    detail: Option<SharedString>,
    active: Option<bool>,
    preview: Option<Image>,
) -> bool {
    let Some(model) = current.as_any().downcast_ref::<VecModel<Row>>() else {
        return false;
    };
    let Some(index) = (0..model.row_count()).find(|index| {
        model
            .row_data(*index)
            .is_some_and(|entry| entry.argument == path)
    }) else {
        return true;
    };
    let Some(mut entry) = model.row_data(index) else {
        return true;
    };
    if let Some(detail) = detail {
        entry.detail = detail;
    }
    if let Some(active) = active {
        entry.active = active;
    }
    if let Some(preview) = preview {
        entry.preview = preview;
    }
    if model.row_data(index).as_ref() != Some(&entry) {
        model.set_row_data(index, entry);
    }
    true
}

fn number(value: &Value) -> Option<f64> {
    value.as_f64().filter(|value| value.is_finite())
}

fn listed_heater(key: &str) -> bool {
    tools::public_device(key)
        && (key == "heater_bed"
            || key.starts_with("extruder") && !key.contains('_')
            || key.starts_with("heater_generic "))
}

fn filament_sensor_name(key: &str) -> Option<&str> {
    let name = key
        .strip_prefix("filament_switch_sensor ")
        .or_else(|| key.strip_prefix("filament_motion_sensor "))?;
    (tools::public_device(key) && !name.to_ascii_lowercase().starts_with("afc")).then_some(name)
}

fn filament_sensor_enabled(data: &Value) -> bool {
    data["enabled"]
        .as_bool()
        .or_else(|| data["sensor_enabled"].as_bool())
        .unwrap_or(true)
}

fn warning_messages(warnings: &Value) -> impl Iterator<Item = &str> {
    let mut seen = HashSet::new();
    array(warnings)
        .iter()
        .filter_map(|warning| warning.as_str().or_else(|| warning["message"].as_str()))
        .map(str::trim)
        .filter(move |message| !message.is_empty() && seen.insert(*message))
}

fn is_persistent_warning(id: &str) -> bool {
    id.starts_with("klipper-warning/") || id.starts_with("moonraker-warning/")
}

fn klipper_message(value: &Value) -> Option<&str> {
    value.as_str().map(str::trim).filter(|message| {
        !message.is_empty()
            && !message.eq_ignore_ascii_case("ready")
            && !message.eq_ignore_ascii_case("printer is ready")
    })
}

fn afc_notification(value: &Value) -> Option<(&str, crate::NotificationLevel)> {
    use crate::NotificationLevel::{Error, Info, Success, Warning};
    let object = value.as_object()?;
    [
        "message",
        "error",
        "alert",
        "current_message",
        "last_message",
        "state_message",
        "stateMessage",
    ]
    .into_iter()
    .find_map(|key| {
        let message = object.get(key)?.as_str()?.trim();
        if message.is_empty() {
            return None;
        }
        let kind = value["type"].as_str().unwrap_or_default().trim();
        let level = match kind.to_ascii_lowercase().as_str() {
            "info" | "information" => Info,
            "success" => Success,
            "warning" | "warn" => Warning,
            "" if key == "alert" => Warning,
            _ => Error,
        };
        Some((message, level))
    })
    .or_else(|| object.values().find_map(afc_notification))
}

fn format_speed_percent(percent: i32) -> String {
    if percent < 1_000 {
        return format!("{percent}%");
    }

    let thousands = percent / 1_000;
    let hundredths = percent % 1_000 / 10;
    match hundredths {
        0 => format!("{thousands}k"),
        n if n % 10 == 0 => format!("{thousands}.{}k", n / 10),
        n => format!("{thousands}.{n:02}k"),
    }
}

fn gcode_path(path: &str) -> String {
    if path.is_empty() {
        "gcodes".to_owned()
    } else {
        format!("gcodes/{path}")
    }
}

fn join_path(folder: &str, name: &str) -> String {
    if folder.is_empty() {
        name.to_owned()
    } else {
        format!("{folder}/{name}")
    }
}

fn duration(seconds: f64) -> String {
    let minutes = (seconds.max(0.) / 60.).ceil() as u64;
    if minutes >= 60 {
        format!("{}h {:02}m", minutes / 60, minutes % 60)
    } else {
        format!("{minutes}m")
    }
}

fn rgb(color: u32) -> slint::Color {
    slint::Color::from_rgb_u8((color >> 16) as u8, (color >> 8) as u8, color as u8)
}

fn config_color(value: &Value, default: u32) -> slint::Color {
    rgb(value.as_str().and_then(theme::parse_rgb).unwrap_or(default))
}

fn config_int(value: &Value, max: i32) -> Option<i32> {
    let value = value.as_i64().or_else(|| value.as_str()?.parse().ok())?;
    (1..=i64::from(max))
        .contains(&value)
        .then_some(value as i32)
}

fn web_qr(url: &str) -> Image {
    use qrcode::{Color, QrCode};
    let Ok(code) = QrCode::new(url) else {
        return Image::default();
    };
    let dimension = code.width();
    let size = ((dimension + 8) * 4) as u32;
    let mut pixels = slint::SharedPixelBuffer::<slint::Rgb8Pixel>::new(size, size);
    for (index, pixel) in pixels.make_mut_slice().iter_mut().enumerate() {
        let col = (index % size as usize) / 4;
        let row = (index / size as usize) / 4;
        let inside = (4..dimension + 4).contains(&col) && (4..dimension + 4).contains(&row);
        let gray = if inside && code[(col - 4, row - 4)] == Color::Dark {
            0
        } else {
            255
        };
        *pixel = slint::Rgb8Pixel {
            r: gray,
            g: gray,
            b: gray,
        };
    }
    Image::from_rgb8(pixels)
}

fn valid_leaf(name: &str) -> bool {
    print_files::valid_path(name)
        && !name.contains('/')
        && !name.starts_with('.')
        && name == name.trim()
}

fn without_last(value: slint::SharedString) -> String {
    let mut value = value.to_string();
    value.pop();
    value
}

fn folder_label<'a>(ui: &Moondash, path: &'a str) -> &'a str {
    if path.is_empty() {
        tr(ui, "root_folder")
    } else {
        path
    }
}

fn folder_entries(listing: &Value) -> Vec<String> {
    let mut entries: Vec<_> = array(&listing["dirs"])
        .iter()
        .filter_map(|item| {
            item.as_str()
                .or_else(|| item["dirname"].as_str())
                .or_else(|| item["name"].as_str())
        })
        .filter(|name| valid_leaf(name))
        .map(str::to_owned)
        .collect();
    entries.sort_by_cached_key(|name| name.to_lowercase());
    entries.dedup();
    entries
}

fn display_size(bytes: u64) -> String {
    if bytes >= 1_048_576 {
        format!("{:.1} MB", bytes as f64 / 1_048_576.)
    } else {
        format!("{:.0} KB", bytes as f64 / 1024.)
    }
}

fn power_request(action: &str) -> Option<(&'static str, &'static str)> {
    match action {
        "restart-klipper" => Some(("printer.restart", "restart")),
        "restart-firmware" => Some(("printer.firmware_restart", "restart")),
        _ => None,
    }
}

fn parent_dir(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(parent, _)| parent)
}

impl State {
    fn heater_limit(&self, heater: &str) -> f64 {
        let settings = &self.object("configfile")["settings"][heater];
        number(&settings["max_temp"])
            .filter(|limit| *limit > 0.)
            .unwrap_or_else(|| match heater {
                "heater_bed" => 120.,
                name if name.starts_with("temperature_fan ") => 120.,
                name if name.starts_with("extruder") => 300.,
                _ => 150.,
            })
    }

    fn update_temperature_dialog(&self, ui: &Moondash, heater: &str) {
        let state = self.object(heater);
        let maximum = self.heater_limit(heater).floor() as i32;
        let target = number(&state["target"]).unwrap_or_default().round() as i32;
        ui.set_temperature_max(maximum);
        ui.set_temperature_target(target);
        ui.set_dialog_current(
            number(&state["temperature"])
                .map(|temperature| format!("{temperature:.0}°C"))
                .unwrap_or_else(|| "--°C".into())
                .into(),
        );
    }

    fn set_temperature(&self, ui: &Moondash, heater: &str, input: &str) {
        let Ok(requested) = input.parse::<i32>() else {
            return;
        };
        let target = requested.clamp(0, self.heater_limit(heater).floor() as i32);
        let (kind, name) = heater.split_once(' ').unwrap_or(("", heater));
        let name = gcode_arg(name);
        let script = if kind == "temperature_fan" {
            format!("SET_TEMPERATURE_FAN_TARGET TEMPERATURE_FAN={name} TARGET={target}")
        } else {
            format!("SET_HEATER_TEMPERATURE HEATER={name} TARGET={target}")
        };
        let change = Change::number(
            format!("Temperature target for {heater}"),
            number(&self.object(heater)["target"]),
            f64::from(target),
            0,
            " °C",
        );
        self.submit_printer_setting(ui, script, vec![change]);
    }

    fn set_fan(&self, ui: &Moondash, fan: &str, input: &str) {
        let Ok(target) = input.parse::<u32>() else {
            return;
        };
        let target = target.min(100);
        let script = if fan == "fan" {
            format!("M106 S{}", (target * 255 + 50) / 100)
        } else if let Some(name) = fan.strip_prefix("fan_generic ") {
            format!(
                "SET_FAN_SPEED FAN={} SPEED={:.2}",
                gcode_arg(name),
                f64::from(target) / 100.
            )
        } else {
            return;
        };
        let change = Change::number(
            format!("Fan speed for {fan}"),
            number(&self.object(fan)["speed"]).map(|speed| speed * 100.),
            f64::from(target),
            0,
            "%",
        );
        self.submit_printer_setting(ui, script, vec![change]);
    }

    fn speed_percent(&self) -> Option<i32> {
        number(&self.object("gcode_move")["speed_factor"])
            .map(|factor| ((factor * 100.).round() as i32).max(1))
    }

    fn speed_acceleration(&self) -> Option<f64> {
        number(&self.object("toolhead")["max_accel"]).filter(|value| *value > 0.)
    }

    fn save_speed_settings(&self, ui: &Moondash) {
        let input = ui.get_speed_acceleration();
        let input = input.trim();
        let acceleration = input
            .parse::<f64>()
            .ok()
            .filter(|value| value.is_finite() && *value > 0.);
        if acceleration.is_none()
            && (!input.is_empty() || self.initial_speed_acceleration.is_some())
        {
            ui.set_dialog_detail(tr(ui, "enter_an_acceleration_greater_than_0").into());
            return;
        }

        let mut commands = Vec::with_capacity(2);
        let mut changes = Vec::with_capacity(2);
        if let Some(acceleration) = acceleration
            && Some(acceleration) != self.initial_speed_acceleration
            && Some(acceleration) != self.speed_acceleration()
        {
            commands.push(format!("SET_VELOCITY_LIMIT ACCEL={acceleration}"));
            changes.push(Change::new(
                "Acceleration",
                self.speed_acceleration()
                    .map(|value| format!("{value} mm/s²")),
                format!("{acceleration} mm/s²"),
            ));
        }
        if let Some(percent) = self.edited_speed_percent
            && Some(percent) != self.speed_percent()
        {
            commands.push(format!("M220 S{percent}"));
            changes.push(Change::number(
                "Print speed",
                self.speed_percent().map(f64::from),
                f64::from(percent),
                0,
                "%",
            ));
        }
        if commands.is_empty() {
            fade_dialog_out(ui);
            ui.set_dialog_mode("".into());
        } else {
            self.submit_printer_setting(ui, commands.join("\n"), changes);
        }
    }

    fn submit_printer_setting(&self, ui: &Moondash, script: String, changes: Vec<Change>) {
        if ui.get_printer_setting_busy() || !ui.get_ready() {
            return;
        }
        ui.set_dialog_detail("".into());
        if self.send_call(
            ui,
            Call::new(
                "printer.gcode.script",
                json!({"script": script}),
                "printer-setting",
            )
            .with_changes(changes),
        ) {
            ui.set_printer_setting_busy(true);
        }
    }

    fn set_print_option(&self, ui: &Moondash, action: &str, value: f64) {
        let tool = self.object("toolhead")["extruder"]
            .as_str()
            .unwrap_or("extruder");
        let (command, change) = match action {
            "set-flow" => {
                let target = value.clamp(1., 300.);
                (format!("M221 S{target:.0}"), self.flow_change(target, 0))
            }
            "set-advance" => {
                let target = value.clamp(0., 1.);
                (
                    format!("SET_PRESSURE_ADVANCE ADVANCE={target:.3}"),
                    Change::number(
                        format!("Pressure advance for {tool}"),
                        number(&self.object(tool)["pressure_advance"]),
                        target,
                        3,
                        "",
                    ),
                )
            }
            "set-smooth" => {
                let target = value.clamp(0., 0.2);
                (
                    format!("SET_PRESSURE_ADVANCE SMOOTH_TIME={target:.3}"),
                    Change::number(
                        format!("Pressure advance smooth time for {tool}"),
                        number(&self.object(tool)["smooth_time"])
                            .or_else(|| number(&self.object(tool)["pressure_advance_smooth_time"])),
                        target,
                        3,
                        " s",
                    ),
                )
            }
            _ => return,
        };
        self.script_with_changes(ui, command, vec![change]);
    }

    /// Babystep the Z gcode offset. The nozzle only moves along when Z is homed,
    /// because Klipper rejects MOVE=1 otherwise.
    fn adjust_z_offset(&self, ui: &Moondash, action: &str, argument: &str) {
        let current = number(&self.object("gcode_move")["homing_origin"][2]).unwrap_or(0.);
        let target = if action == "z-offset-reset" {
            0.
        } else {
            match argument.trim().replace(',', ".").parse::<f64>() {
                Ok(delta) if delta.is_finite() && delta.abs() <= 1. => current + delta,
                _ => return,
            }
        };
        let homed = self.object("toolhead")["homed_axes"]
            .as_str()
            .is_some_and(|axes| axes.contains('z'));
        let mut command = format!("SET_GCODE_OFFSET Z={target:.3}");
        if homed {
            command.push_str(" MOVE=1");
        }
        self.script_with_changes(
            ui,
            command,
            vec![Change::number("Z offset", Some(current), target, 3, " mm")],
        );
    }

    fn flow_change(&self, target: f64, precision: usize) -> Change {
        let current =
            number(&self.object("gcode_move")["extrude_factor"]).map(|value| value * 100.);
        Change::number("Flow", current, target, precision, "%")
    }

    fn change_jog_step(&mut self, distance: f64) {
        Change::new(
            "Jog distance",
            Some(format!("{} mm", self.jog_step)),
            format!("{distance} mm"),
        )
        .record();
        self.jog_step = distance;
    }

    fn request_resource_history(&mut self, ui: &Moondash) {
        if !self.online || self.resource_history_loading {
            return;
        }
        self.resource_history_pages = resources::HistoryPages::default();
        self.resource_history_loading = true;
        self.resource_history_unavailable = !self.resource_history_loaded;
        self.resource_history_stale = false;
        if self
            .calls
            .try_send(Call::new(
                "server.history.totals",
                json!({}),
                "resource-history-totals",
            ))
            .is_err()
        {
            self.fail_resource_history(ui);
            return;
        }
        self.update_resources(ui);
    }

    fn request_resource_history_page(&mut self, ui: &Moondash) {
        let start = self.resource_history_pages.jobs.len();
        if self
            .calls
            .try_send(Call::new(
                "server.history.list",
                json!({"limit": RESOURCE_HISTORY_PAGE_SIZE, "start": start, "order": "desc"}),
                "resource-history-page",
            ))
            .is_err()
        {
            self.fail_resource_history(ui);
        }
    }

    fn fail_resource_history(&mut self, ui: &Moondash) {
        if !self.resource_history_loading {
            return;
        }
        self.resource_history_pages = resources::HistoryPages::default();
        self.resource_history_loading = false;
        self.resource_history_unavailable = !self.resource_history_loaded;
        self.resource_history_stale = self.resource_history_loaded;
        self.resource_history_checked = Some(Instant::now());
        self.update_resources(ui);
    }

    fn publish_resource_history(&mut self, ui: &Moondash) {
        self.resource_history_totals = std::mem::take(&mut self.resource_history_pages.totals);
        self.resource_history_jobs = std::mem::take(&mut self.resource_history_pages.jobs);
        self.resource_history_expected = self.resource_history_pages.expected();
        self.resource_history_partial = false;
        self.resource_history_loaded = true;
        self.resource_history_loading = false;
        self.resource_history_unavailable = false;
        self.resource_history_stale = false;
        self.resource_history_checked = Some(Instant::now());
        self.update_resources(ui);
    }

    fn update_resources(&self, ui: &Moondash) {
        let host = resources::host_metrics(
            &self.host["info"]["system_info"],
            &self.host["stats"],
            &self.host["storage"],
        );
        let palette = ui.global::<Palette>();
        // Fixed chart colors, not the theme's (see Palette.chart-primary).
        let colors = [
            palette.get_chart_primary(),
            palette.get_chart_secondary(),
            palette.get_success(),
        ];
        let track = palette.get_raised();
        let radii = [62., 47., 32.];
        let arcs = radii
            .into_iter()
            .zip([host.cpu_usage, host.memory_usage, host.storage_usage])
            .zip(colors)
            .filter_map(|((radius, percent), color)| Some((radius, 0., percent? / 100., color)))
            .collect::<Vec<_>>();
        ui.set_resource_host_chart(resources::ring_chart(&radii, &arcs, track));
        let metric =
            |icon: &str, label: &str, value: String, detail: String, color| ResourceMetric {
                icon: icons::glyph(icon),
                label: tr(ui, label).into(),
                value: value.into(),
                detail: detail.into(),
                color,
            };
        let missing = "—".to_owned();
        let temperature = host
            .cpu_temperature
            .map_or_else(|| missing.clone(), |value| format!("{value:.1}°C"));
        let memory_detail = match (host.memory_used, host.memory_total) {
            (Some(used), Some(total)) => format!(
                "{} / {}",
                resources::format_bytes(Some(used)),
                resources::format_bytes(Some(total))
            ),
            _ => missing.clone(),
        };
        let storage_detail = match (host.storage_used, host.storage_total) {
            (Some(used), Some(total)) => format!(
                "{} / {}",
                resources::format_bytes(Some(used)),
                resources::format_bytes(Some(total))
            ),
            _ => missing.clone(),
        };
        ui.set_resource_metrics(ModelRc::new(VecModel::from(vec![
            metric(
                "cpu-64-bit",
                "cpu_usage",
                host.cpu_usage
                    .map_or_else(|| missing.clone(), |value| format!("{value:.1}%")),
                format!("{} · {temperature}", tr(ui, "temperature")),
                palette.get_chart_primary(),
            ),
            metric(
                "memory",
                "ram_usage",
                host.memory_usage
                    .map_or_else(|| missing.clone(), |value| format!("{value:.1}%")),
                memory_detail,
                palette.get_chart_secondary(),
            ),
            metric(
                "harddisk",
                "storage",
                host.storage_usage
                    .map_or_else(|| missing.clone(), |value| format!("{value:.1}%")),
                storage_detail,
                palette.get_success(),
            ),
        ])));

        let description = [host.operating_system, host.processor]
            .into_iter()
            .flatten()
            .collect::<Vec<_>>()
            .join(" · ");
        ui.set_resource_system_description(description.into());
        self.update_resource_mcus(ui);
        self.update_resource_history(ui);
    }

    fn update_resource_mcus(&self, ui: &Moondash) {
        let missing = "—".to_owned();
        let mcus = resources::mcu_metrics(&self.status)
            .into_iter()
            .map(|mcu| McuResource {
                name: if mcu.key == "mcu" {
                    "MCU".into()
                } else {
                    mcu.name.into()
                },
                version: mcu.version.unwrap_or_else(|| missing.clone()).into(),
                chipset: mcu.chipset.unwrap_or_else(|| missing.clone()).into(),
                frequency: mcu
                    .frequency_hz
                    .map_or_else(
                        || missing.clone(),
                        |frequency| format!("{:.1} MHz", frequency / 1_000_000.),
                    )
                    .into(),
                temperature: mcu
                    .temperature
                    .map_or_else(
                        || missing.clone(),
                        |temperature| format!("{temperature:.1}°C"),
                    )
                    .into(),
                usage: mcu
                    .usage_percent
                    .map_or_else(|| missing.clone(), |usage| format!("{usage:.0}%"))
                    .into(),
                usage_percent: mcu.usage_percent.unwrap_or_default() as f32,
                has_temperature: mcu.temperature.is_some(),
                has_usage: mcu.usage_percent.is_some(),
            })
            .collect::<Vec<_>>();
        ui.set_resource_has_mcus(!mcus.is_empty());
        set_model(&ui.get_resource_mcus(), &mcus, |model| {
            ui.set_resource_mcus(model)
        });
    }

    fn update_resource_history(&self, ui: &Moondash) {
        let missing = "—".to_owned();
        let palette = ui.global::<Palette>();
        let shutdown_color = slint::Color::from_rgb_u8(156, 39, 176);
        let history =
            resources::history_stats(&self.resource_history_totals, &self.resource_history_jobs);
        let counted = history
            .statuses
            .iter()
            .map(|(_, count)| *count)
            .sum::<u64>();
        let status_label = |status: &str| match status {
            "completed" => tr(ui, "history_status_completed"),
            "cancelled" => tr(ui, "history_status_cancelled"),
            "error" => tr(ui, "history_status_error"),
            "klippy_shutdown" => tr(ui, "history_status_shutdown"),
            "interrupted" => tr(ui, "history_status_interrupted"),
            "in_progress" => tr(ui, "history_status_in_progress"),
            _ => tr(ui, "history_status_other"),
        };
        let mut start = 0.;
        let mut arcs = Vec::new();
        let history_statuses = history
            .statuses
            .iter()
            .map(|(status, count)| {
                let fraction = *count as f64 / counted as f64;
                let color = match status.as_str() {
                    "completed" => palette.get_success(),
                    "cancelled" => palette.get_warning(),
                    "error" => palette.get_error(),
                    "klippy_shutdown" => shutdown_color,
                    "interrupted" => palette.get_chart_secondary(),
                    "in_progress" => palette.get_chart_primary(),
                    _ => palette.get_muted(),
                };
                arcs.push((60., start, fraction, color));
                start += fraction;
                HistoryStatus {
                    label: status_label(status).into(),
                    count: count.to_string().into(),
                    color,
                }
            })
            .collect::<Vec<_>>();
        let total_jobs = if self.resource_history_loaded {
            Some(self.resource_history_jobs.len() as u64)
        } else {
            history.total_jobs
        };
        ui.set_resource_history_chart(resources::ring_chart(&[60.], &arcs, palette.get_raised()));
        ui.set_resource_history_statuses(ModelRc::new(VecModel::from(history_statuses)));
        ui.set_resource_print_count(
            total_jobs
                .map_or_else(|| missing.clone(), |count| count.to_string())
                .into(),
        );
        ui.set_resource_total_time(resources::format_duration(history.total_print_time).into());
        ui.set_resource_longest_time(resources::format_duration(history.longest_job).into());
        ui.set_resource_average_time(
            history
                .total_print_time
                .zip(total_jobs.filter(|count| *count > 0))
                .map(|(time, jobs)| resources::format_duration(Some(time / jobs as f64)))
                .unwrap_or_else(|| missing.clone())
                .into(),
        );
        ui.set_resource_filament(resources::format_filament(history.total_filament_used).into());
        let coverage = if self.resource_history_partial {
            self.resource_history_expected.map_or_else(
                || tr(ui, "history_results_limited").to_owned(),
                |total| {
                    tr(ui, "history_showing_jobs")
                        .replace("{loaded}", &self.resource_history_jobs.len().to_string())
                        .replace("{total}", &total.to_string())
                },
            )
        } else {
            String::new()
        };
        ui.set_resource_history_has_data(self.resource_history_loaded);
        ui.set_resource_history_empty(
            self.resource_history_loaded
                && self.resource_history_jobs.is_empty()
                && history.total_jobs.is_none_or(|count| count == 0),
        );
        ui.set_resource_history_coverage(coverage.into());
        ui.set_resource_history_unavailable(self.resource_history_unavailable);
        ui.set_resource_history_loading(self.resource_history_loading);
        ui.set_resource_history_stale(self.resource_history_stale);
    }

    fn render_rows(&self, ui: &Moondash) {
        let mut rows = Vec::new();
        match (self.page.as_str(), self.tab.as_str()) {
            ("files", _) => {
                let mut path = String::new();
                let crumbs: Vec<_> = self
                    .folder
                    .split('/')
                    .filter(|part| !part.is_empty())
                    .map(|part| {
                        path = join_path(&path, part);
                        row(part, "", "folder", &path, "")
                    })
                    .collect();
                set_model(&ui.get_breadcrumbs(), &crumbs, |model| {
                    ui.set_breadcrumbs(model)
                });
                rows = print_files::entries(
                    &self.file_listing,
                    &self.folder,
                    &self.filter,
                    self.file_sort,
                );
                let history = print_files::HistoryLookup::new(array(&self.file_history["jobs"]));
                for row in &mut rows {
                    if let Some(detail) = self.file_details.get(row.argument.as_str()) {
                        row.detail = print_files::estimated_time(detail)
                            .unwrap_or_default()
                            .into();
                    }
                    if row.action == "file" {
                        history.apply(row);
                        row.active = self.requested_files.contains(row.argument.as_str())
                            && !self.file_details.contains_key(row.argument.as_str());
                    }
                    if let Some(preview) = self.file_previews.get(row.argument.as_str()) {
                        row.preview = preview.clone();
                    }
                }
            }
            ("tune", "objects") => {
                let data = self.object("exclude_object");
                for object in array(&data["objects"]) {
                    let Some(name) = object["name"].as_str() else {
                        continue;
                    };
                    if array(&data["excluded_objects"])
                        .iter()
                        .any(|value| value.as_str() == Some(name))
                    {
                        rows.push(info(name, tr(ui, "excluded")));
                    } else {
                        rows.push(row(name, "", "exclude", name, tr(ui, "skip")));
                    }
                }
                if rows.is_empty() {
                    rows.push(info(tr(ui, "no_printable_objects"), ""));
                }
            }
            ("tune", "queue") => {
                let state = self.queue["queue_state"].as_str().unwrap_or("—");
                rows.push(if state == "paused" {
                    row(
                        tr(ui, "job_queue_warteschlange"),
                        state,
                        "queue-start",
                        "",
                        tr(ui, "start_queue"),
                    )
                } else {
                    row(
                        tr(ui, "job_queue_warteschlange"),
                        state,
                        "queue-pause",
                        "",
                        tr(ui, "pause_queue"),
                    )
                });
                for job in array(&self.queue["queued_jobs"]) {
                    if let (Some(id), Some(filename)) =
                        (job["job_id"].as_str(), job["filename"].as_str())
                    {
                        rows.push(alternate(
                            row(filename, "", "file", filename, tr(ui, "details")),
                            &format!("queue-remove:{id}"),
                            tr(ui, "remove"),
                        ));
                    }
                }
            }
            ("settings", "config") => {
                let system = &self.config["system"];
                let styling = &self.config["styling"];
                let mut dark = row(
                    tr(ui, "dark_mode"),
                    "",
                    "config-toggle",
                    "styling.darkmode",
                    tr(ui, "on"),
                );
                dark.active = styling["darkmode"].as_bool().unwrap_or(true);
                if !dark.active {
                    dark.button = tr(ui, "off").into();
                }
                rows.push(dark);
                rows.push(alternate(
                    row(
                        tr(ui, "colors"),
                        "",
                        "config-color",
                        "styling.primary",
                        tr(ui, "primary"),
                    ),
                    "config-secondary",
                    tr(ui, "secondary"),
                ));
                let mut advanced = row(
                    tr(ui, "advanced_state"),
                    "",
                    "config-toggle",
                    "styling.advanced_states",
                    tr(ui, "off"),
                );
                advanced.active = styling["advanced_states"].as_bool().unwrap_or(false);
                if advanced.active {
                    advanced.button = tr(ui, "on").into();
                }
                rows.push(advanced);
                rows.push(row(
                    tr(ui, "language"),
                    "",
                    "config-language",
                    system["language"].as_str().unwrap_or("auto"),
                    "",
                ));
                rows.push(row(tr(ui, "display_scale"), "", "config-scale", "", ""));
                rows.push(row(tr(ui, "font_size"), "", "config-font-scale", "", ""));
                rows.push(row(
                    tr(ui, "renderer"),
                    "",
                    "config-renderer",
                    renderer::Renderer::from_setting(&self.config).setting_name(),
                    "",
                ));
                rows.push(row(
                    tr(ui, "orientation"),
                    "",
                    "config-rotation",
                    &wayland_output::rotation_setting(&system["rotation"]).to_string(),
                    "",
                ));
                let mut animations = row(
                    tr(ui, "animations"),
                    "",
                    "config-toggle",
                    "styling.animations",
                    tr(ui, "on"),
                );
                animations.active = styling["animations"].as_bool().unwrap_or(true);
                if !animations.active {
                    animations.button = tr(ui, "off").into();
                }
                rows.push(animations);
                let lock_mode = self.lock_mode();
                rows.push(row(tr(ui, "lock_screen"), "", "config-lock", lock_mode, ""));
                if lock_mode == "pin" {
                    rows.push(row(
                        tr(ui, "lock_pin"),
                        "••••",
                        "config-pin",
                        "",
                        tr(ui, "edit"),
                    ));
                }
                let mut idle = row(
                    tr(ui, "display_idle_timeout"),
                    "",
                    "config-toggle",
                    "system.use_idle_timeout",
                    tr(ui, "on"),
                );
                idle.active = system["use_idle_timeout"].as_bool().unwrap_or(true);
                if !idle.active {
                    idle.button = tr(ui, "off").into();
                }
                rows.push(idle);
                if system["use_idle_timeout"].as_bool().unwrap_or(true) {
                    let timeout = system["idle_timeout"].as_u64().unwrap_or(900);
                    rows.push(row(
                        tr(ui, "idle_timeout"),
                        format!("{timeout} s"),
                        "config-timeout",
                        &timeout.to_string(),
                        "",
                    ));
                }
                for axis in ["x", "y", "z"] {
                    let mut invert = row(
                        tr(ui, &format!("invert_{axis}")),
                        "",
                        "config-toggle",
                        &format!("motion.invert_{axis}"),
                        tr(ui, "off"),
                    );
                    invert.active = self.config["motion"][format!("invert_{axis}")]
                        .as_bool()
                        .unwrap_or(false);
                    if invert.active {
                        invert.button = tr(ui, "on").into();
                    }
                    rows.push(invert);
                }
                rows.push(row(
                    tr(ui, "moonraker_ip"),
                    self.endpoint.borrow().as_str(),
                    "config-edit",
                    "websocket.ip",
                    tr(ui, "edit"),
                ));
            }
            ("settings", "shortcuts") => {
                for shortcut in array(&self.config["shortcutbuttons"]) {
                    let name = shortcut["name"].as_str().unwrap_or_default();
                    let mut entry = row(
                        name,
                        shortcut["macro_inactive"].as_str().unwrap_or_default(),
                        "edit-shortcut",
                        name,
                        tr(ui, "edit_shortcut"),
                    );
                    entry.icon = icons::glyph(shortcut["icon"].as_str().unwrap_or_default());
                    // The macro sent when the shortcut is active, shown after the inactive one.
                    entry.alternate = shortcut["macro_active"].as_str().unwrap_or_default().into();
                    rows.push(entry);
                }
            }
            ("settings", "network") => self.update_network_models(ui),
            ("settings", "tools") => match self.tool_view.as_str() {
                "mesh" => {
                    let bed_mesh = self.object("bed_mesh");
                    let active = ["profile_name", "profile", "mesh_name"]
                        .into_iter()
                        .find_map(|key| bed_mesh[key].as_str())
                        .unwrap_or_default()
                        .trim();
                    for profile in tools::mesh_profiles(&bed_mesh["profiles"]) {
                        let detail = profile
                            .variance
                            .map_or_else(|| "--".to_owned(), |variance| format!("{variance:.3}"));
                        let mut entry = row(
                            &profile.name,
                            detail,
                            "mesh-load",
                            &profile.name,
                            tr(ui, "load"),
                        );
                        entry.active = profile.name == active;
                        rows.push(alternate(entry, "mesh-remove", tr(ui, "remove")));
                    }
                }
                "pid" | "camera" => {}
                _ => {
                    if self.has_bed_mesh() {
                        rows.push(Row {
                            icon: icons::glyph("grid"),
                            ..row(tr(ui, "bed_mesh"), "", "tool-mesh", "", "")
                        });
                    }
                    rows.push(Row {
                        icon: icons::glyph("tune-variant"),
                        ..row(tr(ui, "pid_tuning"), "", "tool-pid", "", "")
                    });
                    if !self.webcams.is_empty() {
                        rows.push(Row {
                            icon: icons::glyph("webcam"),
                            ..row(tr(ui, "webcam"), "", "tool-camera", "", "")
                        });
                    }
                }
            },
            ("settings", "host") => {
                self.update_resources(ui);
            }
            ("settings", "updates") => self.render_updates(ui),
            ("debug", _) => {
                ui.set_dev_tab(self.dev_tab.as_str().into());
                ui.set_dev_paused(self.dev_frozen.is_some());
            }
            _ => {}
        }
        for entry in &mut rows {
            if !entry.icon.is_empty() {
                continue;
            }
            entry.icon = icons::glyph(match entry.action.as_str() {
                "webcam" => "webcam",
                "mesh-info" | "mesh-calibrate" => "grid",
                "pid" => "tune-variant",
                "history" => "clock-outline",
                "restart-klipper" | "restart-service" => "restart",
                "reboot" | "sleep" => "power",
                "config-edit" => "pencil",
                _ => "",
            });
        }
        self.update_tool_panel(ui);
        set_model(&ui.get_rows(), &rows, |model| ui.set_rows(model));
    }

    fn update_file_card(&self, ui: &Moondash, path: &str) {
        let detail = self.file_details.get(path).map(|metadata| {
            print_files::estimated_time(metadata)
                .unwrap_or_default()
                .into()
        });
        let active =
            Some(self.requested_files.contains(path) && !self.file_details.contains_key(path));
        let preview = self.file_previews.get(path).cloned();
        if !update_card_row(&ui.get_rows(), path, detail, active, preview) {
            self.render_rows(ui);
        }
    }

    fn show_file_details(&mut self, ui: &Moondash, path: &str) {
        self.metadata = self.file_details.get(path).cloned().unwrap_or_default();
        self.update_print_details(ui);
        if let Some(image) = self.file_previews.get(path) {
            ui.set_dialog_image(image.clone());
        }
        ui.set_file_dialog_loading(ui.get_dialog_image().size().width == 0);
        if !self.try_call(
            ui,
            "server.files.metadata",
            json!({"filename":path}),
            format!("file:{path}"),
        ) {
            ui.set_file_dialog_loading(false);
        }
    }

    fn update_print_details(&self, ui: &Moondash) {
        ui.set_dialog_time(
            print_files::estimated_time(&self.metadata)
                .unwrap_or_default()
                .into(),
        );
        ui.set_dialog_weight(
            print_files::filament_weight(&self.metadata)
                .unwrap_or_default()
                .into(),
        );
        let tools: Vec<_> = if self.status.contains_key("AFC") {
            array(&self.metadata["filament_weights"])
                .iter()
                .enumerate()
                .filter_map(|(index, weight)| {
                    let used = number(weight)
                        .or_else(|| weight.as_str()?.parse().ok())
                        .is_some_and(|weight| weight > 0.);
                    if !used {
                        return None;
                    }
                    let name = format!("T{index}");
                    let selected = self.status.iter().find_map(|(key, lane)| {
                        let key = key.strip_prefix("AFC_stepper ")?;
                        lane["map"]
                            .as_str()
                            .is_some_and(|mapped| mapped.eq_ignore_ascii_case(&name))
                            .then_some((key, lane))
                    });
                    let lane_color = selected.map_or(rgb(0x434343), |(_, lane)| {
                        config_color(&lane["color"], 0x434343)
                    });
                    let luminance = u32::from(lane_color.red()) * 213
                        + u32::from(lane_color.green()) * 715
                        + u32::from(lane_color.blue()) * 72;
                    Some(PrintTool {
                        name: name.into(),
                        color: config_color(&self.metadata["filament_colors"][index], 0x434343),
                        lane: selected.map_or("—", |(key, _)| key).into(),
                        lane_color,
                        lane_ink: if luminance > 165_000 {
                            rgb(0)
                        } else {
                            rgb(0xffffff)
                        },
                    })
                })
                .collect()
        } else {
            Vec::new()
        };
        set_model(&ui.get_print_tools(), &tools, |model| {
            ui.set_print_tools(model)
        });

        let timelapse_keys = [
            "timelapse_settings",
            "gcode_macro TIMELAPSE_TAKE_FRAME",
            "gcode_macro timelapse_take_frame",
            "timelapse",
            "timelapse_mode",
        ];
        ui.set_timelapse_available(
            timelapse_keys
                .iter()
                .any(|key| self.status.contains_key(*key)),
        );
        if let Some(enabled) = timelapse_keys.iter().find_map(|key| {
            let object = self.object(key);
            ["enabled", "enable", "variable_enable"]
                .iter()
                .find_map(|field| {
                    object[field]
                        .as_bool()
                        .or_else(|| object[field].as_i64().map(|value| value != 0))
                })
        }) {
            ui.set_timelapse_enabled(enabled);
        }
    }

    fn browse_to(&mut self, ui: &Moondash, path: String) {
        if !ui.get_folder_picker() || self.invalid_folder_target(ui, &path) {
            return;
        }
        self.browsing_folder = path;
        self.browse_entries.clear();
        ui.set_folder_picker_loading(true);
        ui.set_folder_picker_at_root(self.browsing_folder.is_empty());
        ui.set_folder_picker_path(folder_label(ui, &self.browsing_folder).into());
        ui.set_folder_picker_error("".into());
        ui.set_folder_picker_rows(ModelRc::default());
        self.validate_picker(ui);
        if !self.try_call(
            ui,
            "server.files.get_directory",
            json!({"path":gcode_path(&self.browsing_folder)}),
            format!("browse:{}", self.browsing_folder),
        ) {
            ui.set_folder_picker_loading(false);
        }
    }

    fn invalid_folder_target(&self, ui: &Moondash, path: &str) -> bool {
        ui.get_dialog_folder()
            && (path == self.dialog.argument
                || path.starts_with(&format!("{}/", self.dialog.argument)))
    }

    fn move_target(&self, ui: &Moondash) -> Option<String> {
        let name = ui.get_move_name();
        if !valid_leaf(name.as_str()) || self.invalid_folder_target(ui, &self.destination_folder) {
            return None;
        }
        if !ui.get_dialog_folder()
            && !name.rsplit_once('.').is_some_and(|(_, extension)| {
                extension.eq_ignore_ascii_case("gcode") || extension.eq_ignore_ascii_case("gco")
            })
        {
            return None;
        }
        let target = join_path(&self.destination_folder, name.as_str());
        let prefix = format!("{target}/");
        if target == self.dialog.argument
            || print_files::files(&self.file_listing)
                .iter()
                .filter_map(print_files::filename)
                .any(|path| path == target || ui.get_dialog_folder() && path.starts_with(&prefix))
            || (ui.get_dialog_folder()
                && self.browsing_folder == self.destination_folder
                && self
                    .browse_entries
                    .iter()
                    .any(|entry| entry == name.as_str()))
        {
            return None;
        }
        Some(target)
    }

    fn validate_picker(&self, ui: &Moondash) {
        ui.set_move_valid(ui.get_dialog_mode() == "file-move" && self.move_target(ui).is_some());
        let name = ui.get_folder_name();
        ui.set_folder_create_valid(
            valid_leaf(name.as_str())
                && !self
                    .browse_entries
                    .iter()
                    .any(|entry| entry == name.as_str()),
        );
    }

    fn file_feedback(&self, ui: &Moondash, message: impl Into<SharedString>) {
        let message: SharedString = message.into();
        ui.set_file_feedback(message.clone());
        let weak = ui.as_weak();
        Timer::single_shot(Duration::from_secs(4), move || {
            if let Some(ui) = weak.upgrade()
                && ui.get_file_feedback() == message
            {
                ui.set_file_feedback("".into());
            }
        });
    }

    fn file_operation(&self, ui: &Moondash, method: &'static str, params: Value, tag: &str) {
        if ui.get_file_busy() {
            return;
        }
        ui.set_dialog_detail("".into());
        ui.set_folder_picker_error("".into());
        if self.try_call(ui, method, params, tag) {
            ui.set_file_busy(true);
        }
    }

    fn filter_files(&mut self, ui: &Moondash, value: &str) {
        self.filter = value.into();
        ui.set_filter(value.into());
        ui.set_file_page(0);
        self.render_rows(ui);
    }

    fn dialog(
        &mut self,
        ui: &Moondash,
        title: &str,
        detail: &str,
        mode: &str,
        action: &str,
        argument: &str,
    ) {
        // Crossfade from a dialog this one replaces, before its fields are reset.
        fade_dialog_out(ui);
        self.dialog = Dialog {
            action: action.into(),
            argument: argument.into(),
        };
        ui.set_dialog_title(title.into());
        ui.set_dialog_detail(detail.into());
        ui.set_dialog_value("".into());
        ui.set_dialog_image(Image::default());
        ui.set_dialog_folder(false);
        ui.set_dialog_time("".into());
        ui.set_dialog_weight("".into());
        ui.set_file_dialog_loading(false);
        ui.set_folder_picker(false);
        ui.set_print_lane_picker(false);
        ui.set_dialog_icon("".into());
        let (label, danger) = confirm_button(action);
        ui.set_dialog_confirm_label(tr(ui, label).into());
        ui.set_dialog_danger(danger);
        ui.set_dialog_unit("".into());
        ui.set_dialog_current("".into());
        ui.set_dialog_limit("".into());
        ui.set_dialog_secret(false);
        ui.set_keyboard_target(if mode == "text" {
            "dialog".into()
        } else {
            "".into()
        });
        ui.set_dialog_mode(mode.into());
    }

    fn show_color_picker(
        &mut self,
        ui: &Moondash,
        title: &str,
        action: &str,
        argument: &str,
        selected: u32,
        mut extras: Vec<u32>,
    ) {
        let theme_color = action == "theme-color";
        let colors = if theme_color {
            &theme::SWATCHES[4..]
        } else {
            &theme::SWATCHES[..]
        };
        let mut seen = HashSet::new();
        extras.retain(|color| seen.insert(*color));
        if !colors.contains(&selected) && !extras.contains(&selected) {
            extras.push(selected);
        }
        let swatch = |color: &u32| ColorSwatch {
            hex: format!("#{color:06X}").into(),
            fill: rgb(*color),
        };
        let extra_title = if theme_color {
            tr(ui, "default_colors")
        } else {
            tr(ui, "other_lane_colors")
        };
        ui.set_picker_swatches(ModelRc::new(VecModel::from(
            colors.iter().map(swatch).collect::<Vec<_>>(),
        )));
        ui.set_picker_extras(ModelRc::new(VecModel::from(
            extras.iter().map(swatch).collect::<Vec<_>>(),
        )));
        ui.set_picker_selected(rgb(selected));
        ui.set_picker_extras_title(extra_title.into());
        ui.set_picker_enabled(theme_color);
        self.dialog(ui, title, "", "color", action, argument);
    }

    fn open_shortcut_editor(&mut self, ui: &Moondash, name: Option<&str>) {
        let items = array(&self.config["shortcutbuttons"]);
        let item = if let Some(name) = name {
            let Some(item) = items
                .iter()
                .find(|item| item["name"].as_str() == Some(name))
            else {
                return;
            };
            item
        } else if items.len() < 3 {
            &Value::Null
        } else {
            return;
        };
        let field = |key| item[key].as_str().unwrap_or_default().into();
        ui.set_shortcut_name(field("name"));
        ui.set_shortcut_icon(item["icon"].as_str().unwrap_or(shortcuts::ICONS[0]).into());
        ui.set_shortcut_icon_glyph(icons::glyph(ui.get_shortcut_icon().as_str()));
        ui.set_shortcut_inactive(field("macro_inactive"));
        ui.set_shortcut_active(field("macro_active"));
        let kind = item["active_type"].as_str().unwrap_or_default();
        let config = item["active_config"].as_str().unwrap_or_default();
        let sensor = format!("{kind} {config}");
        let sensor = sensor.trim();
        ui.set_shortcut_sensor_hidden(!sensor.is_empty() && !tools::public_device(sensor));
        ui.set_shortcut_sensor(sensor.into());
        ui.set_shortcut_error("".into());
        let (macros, sensors) = shortcuts::suggestions(&self.status);
        let model = |options: Vec<ShortcutOption>| ModelRc::new(VecModel::from(options));
        ui.set_shortcut_icons(model(
            shortcuts::ICONS
                .iter()
                .map(|icon| ShortcutOption {
                    label: (*icon).into(),
                    icon: icons::glyph(icon),
                })
                .collect(),
        ));
        let options = |items: Vec<String>| {
            model(
                items
                    .into_iter()
                    .map(|item| ShortcutOption {
                        label: item.into(),
                        icon: "".into(),
                    })
                    .collect(),
            )
        };
        ui.set_shortcut_macros(options(macros));
        ui.set_shortcut_sensors(options(sensors));
        self.shortcut_editing = name.map(str::to_owned);
        ui.set_shortcut_editor(true);
    }

    fn shortcut_config(&self, ui: &Moondash) -> Result<(String, Value), String> {
        let text = match fs::read_to_string(&self.config_path) {
            Ok(text) => text,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                ui.get_config_text().to_string()
            }
            Err(error) => return Err(error.to_string()),
        };
        let config = config::parse(&text)?;
        Ok((text, config))
    }

    fn save_shortcut(&mut self, ui: &Moondash) -> Result<(), String> {
        let name = ui.get_shortcut_name();
        let icon = ui.get_shortcut_icon();
        let inactive = ui.get_shortcut_inactive();
        let active = ui.get_shortcut_active();
        let sensor = ui.get_shortcut_sensor();
        let name = name.trim();
        let inactive = inactive.trim();
        let active = active.trim();
        if name.is_empty() || name.contains(['[', ']', '\n', '\r']) {
            return Err(tr(ui, "enter_a_unique_shortcut_name").into());
        }
        if inactive.is_empty()
            || [inactive, active]
                .iter()
                .any(|value| value.starts_with('_') || value.contains(['\n', '\r']))
        {
            return Err(tr(ui, "enter_a_single_line_g_code_command").into());
        }
        if icon.is_empty() || icon.contains(['\n', '\r']) || sensor.contains(['\n', '\r']) {
            return Err(tr(ui, "enter_a_valid_value").into());
        }
        let (mut text, config) = self.shortcut_config(ui)?;
        let items = array(&config["shortcutbuttons"]);
        let previous = self.shortcut_editing.as_deref();
        let existing = previous.and_then(|name| {
            items
                .iter()
                .find(|item| item["name"].as_str() == Some(name))
        });
        if (previous.is_some() && existing.is_none()) || (previous.is_none() && items.len() >= 3) {
            return Err(tr(ui, "shortcut_list_changed").into());
        }
        let section = shortcuts::section(name);
        if config.as_object().is_some_and(|sections| {
            sections.keys().any(|key| {
                key.eq_ignore_ascii_case(&section)
                    && !previous
                        .is_some_and(|old| key.eq_ignore_ascii_case(&shortcuts::section(old)))
            })
        }) {
            return Err(tr(ui, "enter_a_unique_shortcut_name").into());
        }
        if let Some(old) = previous.filter(|old| *old != name) {
            text = shortcuts::alter_section(&text, old, Some(name));
        }
        let (kind, sensor_name) = sensor.trim().split_once(' ').unwrap_or((sensor.trim(), ""));
        let threshold = existing
            .filter(|item| {
                item["active_type"].as_str().unwrap_or_default() == kind
                    && item["active_config"].as_str().unwrap_or_default() == sensor_name
            })
            .and_then(|item| item["active_threshold"].as_f64())
            .map(|threshold| threshold.to_string())
            .unwrap_or_else(|| shortcuts::threshold(kind).unwrap_or_default().to_owned());
        for (key, value) in [
            ("icon", icon.trim()),
            ("macro_inactive", inactive),
            ("macro_active", active),
            ("active_type", kind),
            ("active_config", sensor_name),
            ("active_threshold", threshold.as_str()),
        ] {
            text = config::with_value(&text, &section, key, value);
        }
        let mut names = items
            .iter()
            .filter_map(|item| item["name"].as_str())
            .map(|item| if Some(item) == previous { name } else { item }.to_owned())
            .collect::<Vec<_>>();
        if previous.is_none() {
            names.push(name.into());
        }
        self.persist_config(ui, &shortcuts::order(text, &names))
    }

    fn modify_shortcuts(&mut self, ui: &Moondash, action: &str, name: &str) -> Result<(), String> {
        let (mut text, config) = self.shortcut_config(ui)?;
        let mut names = array(&config["shortcutbuttons"])
            .iter()
            .filter_map(|item| item["name"].as_str().map(str::to_owned))
            .collect::<Vec<_>>();
        let Some(index) = names.iter().position(|candidate| candidate == name) else {
            return Ok(());
        };
        match action {
            "shortcut-up" if index > 0 => names.swap(index, index - 1),
            "shortcut-down" if index + 1 < names.len() => names.swap(index, index + 1),
            "shortcut-remove" => {
                names.remove(index);
                text = shortcuts::alter_section(&text, name, None);
            }
            _ => return Ok(()),
        }
        self.persist_config(ui, &shortcuts::order(text, &names))
    }

    fn confirm_power(&self, ui: &Moondash) {
        if ui.get_power_busy() || ui.get_update_print_blocked() {
            return;
        }
        let selection = ui.get_power_selection();
        ui.set_power_error("".into());
        // Shutdown and reboot go straight to the host, so they work without Moonraker.
        if matches!(selection.as_str(), "shutdown" | "reboot") {
            ui.set_power_busy(true);
            self.host_power(&selection, "power-command");
            return;
        }
        let Some((method, _)) = power_request(&selection) else {
            return;
        };
        if self.online && self.try_call(ui, method, json!({}), "power-command") {
            ui.set_power_busy(true);
        }
    }

    /// Shut down or reboot through systemd-logind; the result comes back as a reply
    /// with `tag`.
    fn host_power(&self, action: &str, tag: &str) {
        log::info!(target: "moondash::ui", "Requested host {action}");
        let (action, tag) = (action.to_owned(), tag.to_owned());
        let tx = self.background.clone();
        self.runtime.spawn(async move {
            let result = crate::host_power::request(&action)
                .await
                .map(|()| Value::Null);
            if let Err(error) = &result {
                log::warn!(target: "moondash::ui", "host {action} failed: {error}");
            }
            let _ = tx.send(Background::Reply(tag, result));
        });
    }

    fn action(&mut self, ui: &Moondash, action: &str, argument: &str) {
        if self.afc_action(ui, action, argument) {
            return;
        }
        match action {
            "dismiss" => ui.set_message("".into()),
            "dismiss-notification" => self.dismiss_notification(ui, argument),
            "reconnect-moonraker" if !self.online => self.endpoint.send_modify(|_| {}),
            "show-updates" => self.navigate(ui, "settings", "updates"),
            "refresh" => self.refresh(ui),
            "history-refresh" => self.request_resource_history(ui),
            "dev-tab" => {
                self.dev_tab = dev::TABS[dev::tab_index(argument)].into();
                self.dev_tree_changed = true;
                self.render_rows(ui);
                self.render_dev(ui);
            }
            "dev-pause" => {
                self.toggle_dev_pause(ui);
                self.render_rows(ui);
                self.render_dev(ui);
            }
            "dev-node" => {
                self.toggle_dev_node(argument);
                self.render_dev(ui);
            }
            "dev-expand-all" | "dev-collapse-all" => {
                self.expand_dev_tree(ui, action == "dev-expand-all");
                self.render_dev(ui);
            }
            // Copy reads this property right after the action returns.
            "dev-copy" => ui.set_diagnostics(self.dev_text(ui).into()),
            "dev-copied" => self.file_feedback(ui, tr(ui, "copied")),
            "dev-save" => match dev::save_dump(&self.dev_text(ui), &self.config_path) {
                Ok(path) => {
                    let shown = std::env::var("HOME")
                        .ok()
                        .and_then(|home| {
                            path.strip_prefix(home)
                                .ok()
                                .map(|rest| format!("~/{}", rest.display()))
                        })
                        .unwrap_or_else(|| path.display().to_string());
                    log::info!(target: "moondash::ui", "Saved developer dump to {}", path.display());
                    self.file_feedback(ui, format!("{}: {shown}", tr(ui, "saved")));
                }
                Err(error) => ui.set_message(format!("{}: {error}", tr(ui, "save")).into()),
            },
            "tool-mesh" if self.has_bed_mesh() => {
                self.navigate_tool(ui, "mesh");
                self.render_rows(ui);
            }
            "mesh-open-3d" if self.tool_view == "mesh" && ui.get_tool_mesh_3d_available() => {
                self.mesh_surface =
                    mesh_view::Surface::from_mesh(self.object("bed_mesh"), self.object("toolhead"));
                if let Some(surface) = &self.mesh_surface {
                    let (geometry, markers) = surface.render(-34., 37.);
                    self.mesh_scene.borrow_mut().set_geometry(Some(geometry));
                    ui.set_tool_mesh_markers(ModelRc::new(VecModel::from(markers)));
                    ui.set_tool_mesh_3d_open(true);
                }
            }
            "mesh-close-3d" => self.close_mesh_view(ui),
            "tool-pid" => {
                if !self
                    .heater_rows(ui)
                    .any(|heater| heater.argument == self.pid_heater)
                {
                    let first_heater = self
                        .heater_rows(ui)
                        .next()
                        .map(|heater| heater.argument.to_string());
                    if let Some(heater) = first_heater {
                        self.select_pid_heater(heater);
                    }
                }
                self.navigate_tool(ui, "pid");
                self.render_rows(ui);
            }
            "tool-camera" if !self.webcams.is_empty() => {
                if !self
                    .webcams
                    .iter()
                    .any(|camera| Some(camera.id.as_str()) == self.webcam_id.as_deref())
                {
                    self.webcam_id = self.webcams.first().map(|camera| camera.id.clone());
                }
                self.navigate_tool(ui, "camera");
                ui.set_tool_image(Image::default());
                self.refresh_webcam_image(ui);
                self.render_rows(ui);
            }
            "tools-home" => {
                self.navigate_tool(ui, "");
                self.close_mesh_view(ui);
                self.webcam_feed = None;
                ui.set_tool_image(Image::default());
                self.render_rows(ui);
            }
            "webcam-select" => {
                let camera = argument
                    .parse::<usize>()
                    .ok()
                    .and_then(|index| self.webcams.get(index));
                if let Some(camera) = camera {
                    self.webcam_id = Some(camera.id.clone());
                    ui.set_tool_image(Image::default());
                    self.refresh_webcam_image(ui);
                    self.render_rows(ui);
                }
            }
            "webcam-refresh-list" => {
                self.request_webcams(ui);
                self.render_rows(ui);
            }
            "pid-heater" if !self.pid_running => {
                let selected = argument
                    .parse::<usize>()
                    .ok()
                    .and_then(|index| self.heater_rows(ui).nth(index))
                    .map(|heater| heater.argument.to_string());
                if let Some(heater) = selected {
                    log::info!(target: "moondash::ui", "Selected PID heater {heater}");
                    self.select_pid_heater(heater);
                    self.render_rows(ui);
                }
            }
            "pid-digit" => {
                self.pid_target = tools::append_pid_digit(&self.pid_target, argument);
                self.pid_complete = false;
                self.render_rows(ui);
            }
            "pid-clear" => {
                self.pid_target.clear();
                self.pid_complete = false;
                self.render_rows(ui);
            }
            "pid-backspace" => {
                self.pid_target.pop();
                self.pid_complete = false;
                self.render_rows(ui);
            }
            "pid-run" => self.run_pid_calibration(ui),
            "power" => {
                ui.set_power_selection("".into());
                ui.set_power_error("".into());
                self.dialog(ui, tr(ui, "power_options"), "", "power", "", "");
            }
            "shutdown" | "reboot" | "restart-klipper" | "restart-firmware"
                if ui.get_dialog_mode() == "power" =>
            {
                // Opening the power menu and picking a tile is deliberate enough; run it.
                // Only the Klipper restarts need Moonraker.
                let host = matches!(action, "shutdown" | "reboot");
                if (host || self.online) && !ui.get_update_print_blocked() && !ui.get_power_busy() {
                    ui.set_power_error("".into());
                    ui.set_power_selection(action.into());
                    self.confirm_power(ui);
                }
            }
            "clear-message" => self.script(ui, "M117"),
            "clear-file" => self.script(ui, "SDCARD_RESET_FILE"),
            "reprint" => {
                let path = self.filename.clone();
                if !path.is_empty() {
                    self.action(ui, "file", &path);
                }
            }
            "show-objects" => {
                self.update_skip_objects(ui);
                ui.set_skip_dialog_open(true);
            }
            "skip-close" => self.close_skip_dialog(ui),
            "show-queue" => self.navigate(ui, "tune", "queue"),
            "show-afc" => self.navigate(ui, "tune", "afc"),
            "file-sort" => {
                self.file_sort = argument.parse().unwrap_or_default();
                ui.set_file_sort(i32::from(self.file_sort));
                ui.set_file_page(0);
                self.render_rows(ui);
            }
            "file-filter" => ui.set_keyboard_target("filter".into()),
            "file-context" => {
                use slint::Model;
                let model = ui.get_rows();
                if let Some(entry) = model
                    .iter()
                    .find(|entry| entry.argument == argument && !entry.alternate.is_empty())
                {
                    self.dialog(
                        ui,
                        entry.title.as_str(),
                        "",
                        "file-context",
                        entry.alternate.as_str(),
                        argument,
                    );
                    ui.set_dialog_folder(entry.action == "folder");
                    ui.set_dialog_image(entry.preview);
                    if entry.action == "file" {
                        self.show_file_details(ui, argument);
                    }
                }
            }
            "delete-selected" => {
                fade_dialog_out(ui);
                ui.set_dialog_detail("".into());
                ui.set_dialog_mode("file-delete".into());
            }
            "apply-delete" => {
                let method = if ui.get_dialog_folder() {
                    "server.files.delete_directory"
                } else {
                    "server.files.delete_file"
                };
                self.file_operation(
                    ui,
                    method,
                    json!({"path":gcode_path(&self.dialog.argument)}),
                    "file-deleted",
                );
            }
            "file-context-back" => {
                fade_dialog_out(ui);
                ui.set_dialog_detail("".into());
                ui.set_dialog_mode("file-context".into());
            }
            "move-selected" => {
                let path = self.dialog.argument.as_str();
                self.destination_folder = parent_dir(path).to_owned();
                ui.set_move_destination(folder_label(ui, &self.destination_folder).into());
                fade_dialog_out(ui);
                ui.set_move_name(print_files::leaf(path).into());
                ui.set_dialog_detail("".into());
                ui.set_dialog_mode("file-move".into());
                self.validate_picker(ui);
            }
            "browse-destination" => {
                ui.set_folder_picker(true);
                ui.set_folder_create(false);
                self.browse_to(ui, self.destination_folder.clone());
            }
            "close-folder-picker" => {
                fade_dialog_out(ui);
                ui.set_folder_picker(false);
            }
            "browse-folder" => self.browse_to(ui, argument.to_owned()),
            "browse-folder-up" => self.browse_to(ui, parent_dir(&self.browsing_folder).to_owned()),
            "select-this-folder" => {
                self.destination_folder.clone_from(&self.browsing_folder);
                ui.set_move_destination(folder_label(ui, &self.destination_folder).into());
                fade_dialog_out(ui);
                ui.set_folder_picker(false);
                self.validate_picker(ui);
            }
            "start-new-folder" => {
                ui.set_folder_name("".into());
                ui.set_folder_create(true);
                ui.set_keyboard_target("folder-name".into());
                self.validate_picker(ui);
            }
            "cancel-new-folder" => ui.set_folder_create(false),
            "new-folder-keyboard" => ui.set_keyboard_target("folder-name".into()),
            "filename-keyboard" => ui.set_keyboard_target("move-name".into()),
            "apply-new-folder" if ui.get_folder_create_valid() => {
                let name = ui.get_folder_name();
                if valid_leaf(name.as_str())
                    && !self
                        .browse_entries
                        .iter()
                        .any(|existing| existing == name.as_str())
                {
                    let path = join_path(&self.browsing_folder, name.as_str());
                    self.file_operation(
                        ui,
                        "server.files.post_directory",
                        json!({"path":gcode_path(&path)}),
                        &format!("folder-created:{path}"),
                    );
                }
            }
            "apply-move" => {
                if let Some(path) = self.move_target(ui) {
                    self.file_operation(
                        ui,
                        "server.files.move",
                        json!({
                            "source": gcode_path(&self.dialog.argument), "dest": gcode_path(&path)
                        }),
                        "file-moved",
                    );
                }
            }
            "print-file"
                if ui.get_dialog_mode() == "print"
                    && ui.get_ready()
                    && !ui.get_printing()
                    && !ui.get_paused() =>
            {
                self.file_operation(
                    ui,
                    "printer.print.start",
                    json!({"filename": self.dialog.argument}),
                    "file-printed",
                );
            }
            "queue-file" if ui.get_dialog_mode() == "print" => {
                self.file_operation(
                    ui,
                    "server.job_queue.post_job",
                    json!({"filenames": [self.dialog.argument]}),
                    "file-queued",
                );
            }
            "print-tool" => self.open_lane_switch(ui, argument),
            "close-print-lanes" => {
                self.print_mapping = None;
                fade_dialog_out(ui);
                ui.set_print_lane_picker(false);
            }
            "apply-print-lane" => {
                if let Some(tool) = self
                    .print_mapping
                    .take()
                    .filter(|_| self.status.contains_key(&format!("AFC_stepper {argument}")))
                {
                    self.file_operation(ui, "printer.gcode.script", json!({"script": format!("SET_MAP LANE={} MAP={}", gcode_arg(argument), gcode_arg(&tool))}), &format!("print-map:{tool}:{argument}"));
                    fade_dialog_out(ui);
                    ui.set_print_lane_picker(false);
                }
            }
            "print-timelapse" if ui.get_timelapse_available() => {
                let enabled = !ui.get_timelapse_enabled();
                self.file_operation(
                    ui,
                    "machine.timelapse.post_settings",
                    json!({"enabled":enabled}),
                    if enabled {
                        "timelapse:on"
                    } else {
                        "timelapse:off"
                    },
                );
            }
            "config-language" if matches!(argument, "auto" | "en" | "de") => {
                let value = if argument == "auto" { "null" } else { argument };
                self.change_setting(ui, "system.language", value);
            }
            "config-toggle" => {
                if let Some((section, key)) = argument.split_once('.') {
                    let value = !self.config[section][key].as_bool().unwrap_or_default();
                    self.change_setting(ui, argument, if value { "true" } else { "false" });
                }
            }
            "config-scale" | "config-font-scale" => {
                let (path, min, max, current) = if action == "config-scale" {
                    (
                        "styling.zoom",
                        config::MIN_DISPLAY_SCALE,
                        config::MAX_DISPLAY_SCALE,
                        config::display_scale(&self.config),
                    )
                } else {
                    (
                        "styling.font_scale",
                        config::MIN_FONT_SCALE,
                        config::MAX_FONT_SCALE,
                        config::font_scale(&self.config),
                    )
                };
                if let Ok(percent) = argument.parse::<i32>()
                    && (min..=max).contains(&percent)
                    && percent != current
                {
                    self.change_setting(ui, path, &format!("{:.2}", percent as f64 / 100.));
                }
            }
            "config-renderer" if matches!(argument, "auto" | "software") => {
                if let Err(error) = self.save_setting(ui, "system.renderer", argument) {
                    ui.set_message(error.into());
                    return;
                }
                let wanted = renderer::Renderer::from_setting(&self.config);
                match renderer::active() {
                    Some((_, true)) => {
                        log::warn!(target: "moondash::renderer", "--renderer overrides the renderer setting");
                        ui.set_message(tr(ui, "renderer_forced_by_argument").into());
                    }
                    Some((running, false)) if running == wanted => {}
                    _ => renderer::request_restart(),
                }
            }
            "config-rotation" if matches!(argument, "0" | "90" | "180" | "270") => {
                self.change_setting(ui, "system.rotation", argument);
            }
            "unlock" => self.unlock(ui, argument),
            // Dev page: show the lock screen without waiting for the display to sleep.
            "dev-lock" => self.lock(ui),
            "dev-test-notifications" => {
                self.test_notifications = dev::TEST_NOTIFICATIONS.iter().collect();
                self.update_notifications(ui);
                self.navigate(ui, "home", "");
            }
            "dev-force-touch-keyboard" => {
                let value = if ui.get_force_touch_keyboard() {
                    "false"
                } else {
                    "true"
                };
                self.change_setting(ui, "dev.force_touch_keyboard", value);
            }
            "dev-simulate-afc" => {
                if self.afc_simulation.borrow().is_some() {
                    log::info!(target: "moondash::ui", "AFC simulation stopped");
                    *self.afc_simulation.borrow_mut() = None;
                    self.sim_replies.borrow_mut().clear();
                    ui.set_dev_simulating_afc(false);
                    let real = if self.simulation.borrow().is_some() {
                        self.real_status.clone()
                    } else {
                        std::mem::take(&mut self.real_status)
                    };
                    self.set_status(ui, real);
                } else {
                    log::info!(target: "moondash::ui", "AFC simulation started");
                    if self.simulation.borrow().is_none() {
                        self.real_status = self.status.clone();
                    }
                    *self.afc_simulation.borrow_mut() = Some(afc::AfcSimulation::new());
                    ui.set_dev_simulating_afc(true);
                    self.set_status(ui, self.real_status.clone());
                }
            }
            "open-network" => self.navigate(ui, "settings", "network"),
            // Dev page: fake a network state for the shortcut bar's network button.
            "dev-network" => {
                self.network_sim = argument.to_owned();
                ui.set_dev_network(argument.into());
                self.update_shortcuts(ui);
            }
            "dev-power-test" if matches!(argument, "live" | "preview" | "pulse") => {
                ui.set_dev_power_test(argument.into());
            }
            "dev-afc-insert" => {
                if let Some(simulation) = self.afc_simulation.borrow_mut().as_mut() {
                    simulation.insert_filament();
                }
            }
            "dev-simulate" => {
                if self.simulation.borrow().is_some() {
                    self.stop_simulation(ui);
                } else {
                    log::info!(target: "moondash::ui", "Print simulation started");
                    self.real_status = self.status.clone();
                    *self.simulation.borrow_mut() = Some(Simulation::new());
                    ui.set_dev_simulating(true);
                    self.set_status(ui, self.real_status.clone());
                }
            }
            "config-lock" if matches!(argument, "off" | "swipe" | "pin") => {
                if argument == "pin" && self.lock_pin().is_none() {
                    // Choose the PIN first; the mode switches once it is saved.
                    ui.set_pin_dialog(true);
                } else {
                    self.change_setting(ui, "system.lock_mode", argument);
                }
            }
            "config-pin" => ui.set_pin_dialog(true),
            "lock-pin-set"
                if (4..=8).contains(&argument.len())
                    && argument.bytes().all(|byte| byte.is_ascii_digit()) =>
            {
                if let Err(error) = self
                    .save_setting(ui, "system.lock_pin", argument)
                    .and_then(|()| self.save_setting(ui, "system.lock_mode", "pin"))
                {
                    ui.set_message(error.into());
                    return;
                }
                fade_dialog_out(ui);
                ui.set_pin_dialog(false);
                self.render_rows(ui);
            }
            "config-timeout" if matches!(argument, "60" | "300" | "900" | "1800" | "3600") => {
                self.change_setting(ui, "system.idle_timeout", argument);
            }
            "config-color" | "config-secondary" => {
                let key = if action == "config-secondary" {
                    "secondary"
                } else {
                    "primary"
                };
                let defaults = theme::theme_defaults(ui.get_dark());
                let default = defaults[usize::from(key == "secondary")];
                let selected = self.config["styling"][key]
                    .as_str()
                    .and_then(theme::parse_rgb)
                    .unwrap_or(default);
                let title = if key == "primary" {
                    tr(ui, "choose_primary_color")
                } else {
                    tr(ui, "choose_secondary_color")
                };
                self.show_color_picker(ui, title, "theme-color", key, selected, defaults.to_vec());
            }
            "config-edit" if argument == "websocket.ip" => {
                let initial = self.endpoint.borrow().clone();
                self.dialog(
                    ui,
                    tr(ui, "moonraker_ip"),
                    tr(ui, "host_and_port_or_url"),
                    "text",
                    action,
                    argument,
                );
                ui.set_dialog_value(initial.into());
            }
            "edit-shortcut" => self.open_shortcut_editor(ui, Some(argument)),
            "add-shortcut" => self.open_shortcut_editor(ui, None),
            "shortcut-cancel" => {
                fade_dialog_out(ui);
                ui.set_shortcut_editor(false);
                ui.set_keyboard_target("".into());
            }
            "shortcut-save" => match self.save_shortcut(ui) {
                Ok(()) => {
                    fade_dialog_out(ui);
                    ui.set_shortcut_editor(false);
                }
                Err(error) => ui.set_shortcut_error(error.into()),
            },
            "shortcut-name" => ui.set_shortcut_name(argument.into()),
            "shortcut-inactive" => ui.set_shortcut_inactive(argument.into()),
            "shortcut-active" => ui.set_shortcut_active(argument.into()),
            "shortcut-sensor" => {
                ui.set_shortcut_sensor_hidden(
                    !argument.is_empty() && !tools::public_device(argument),
                );
                ui.set_shortcut_sensor(argument.into());
            }
            "shortcut-icon" => {
                ui.set_shortcut_icon(argument.into());
                ui.set_shortcut_icon_glyph(icons::glyph(argument));
            }
            "shortcut-up" | "shortcut-down" | "shortcut-remove" => {
                if let Err(error) = self.modify_shortcuts(ui, action, argument) {
                    ui.set_message(error.into());
                }
            }
            "emergency" => self.call(ui, "printer.emergency_stop", json!({}), "emergency"),
            "pause" => self.call(ui, "printer.print.pause", json!({}), "pause"),
            "resume" => self.call(ui, "printer.print.resume", json!({}), "resume"),
            "cancel" => self.dialog(
                ui,
                tr(ui, "cancel_print_question"),
                "",
                "confirm",
                action,
                argument,
            ),
            "folder" | "up" => {
                self.folder = if action == "up" {
                    parent_dir(&self.folder).to_owned()
                } else {
                    argument.to_owned()
                };
                ui.set_file_page(0);
                self.render_rows(ui);
            }
            "file" => {
                self.dialog(
                    ui,
                    print_files::display_name(argument),
                    "",
                    "print",
                    action,
                    argument,
                );
                self.show_file_details(ui, argument);
            }
            action if action.starts_with("queue-remove:") => {
                self.dialog(
                    ui,
                    tr(ui, "remove_queued_job_question"),
                    argument,
                    "confirm",
                    "queue-remove",
                    &action["queue-remove:".len()..],
                );
            }
            "queue-start" => self.dialog(
                ui,
                tr(ui, "start_job_queue_question"),
                "",
                "confirm",
                action,
                argument,
            ),
            "queue-pause" => self.call(ui, "server.job_queue.pause", json!({}), "queue"),
            "home" => self.motion(ui, format!("G28 {argument}")),
            "set-step" => {
                if let Ok(distance) = argument.parse() {
                    self.change_jog_step(distance);
                    ui.set_jog_step(distance as f32);
                }
            }
            "load-filament" => self.motion(ui, "LOAD_FILAMENT"),
            "unload-filament" => self.motion(ui, "UNLOAD_FILAMENT"),
            "toggle-filament-sensor" => {
                if let Some(name) = filament_sensor_name(argument)
                    && let Some(data) = self.status.get(argument)
                {
                    let before = filament_sensor_enabled(data);
                    let enable = u8::from(!before);
                    let state = |enabled| if enabled { "enabled" } else { "disabled" };
                    self.submit_control(
                        ui,
                        format!(
                            "SET_FILAMENT_SENSOR SENSOR={} ENABLE={enable}",
                            gcode_arg(name)
                        ),
                        vec![Change::new(
                            format!("Filament sensor {name}"),
                            Some(state(before).into()),
                            state(!before),
                        )],
                    );
                }
            }
            "z-tilt" => self.motion(ui, "Z_TILT_ADJUST"),
            "qgl" => self.motion(
                ui,
                if self.status.contains_key("gcode_macro QGL") {
                    "QGL"
                } else {
                    "QUAD_GANTRY_LEVEL"
                },
            ),
            "z-offset-adjust" | "z-offset-reset" => self.adjust_z_offset(ui, action, argument),
            "set-flow" | "set-advance" | "set-smooth" => {
                if let Ok(value) = argument.trim().replace(',', ".").parse::<f64>()
                    && value.is_finite()
                {
                    self.set_print_option(ui, action, value);
                }
            }
            "disable-motors" => self.dialog(
                ui,
                tr(ui, "disable_motors_question"),
                "",
                "confirm",
                action,
                argument,
            ),
            "jog-plus" | "jog-minus" => {
                let inverted = self.config["motion"]
                    [format!("invert_{}", argument.to_ascii_lowercase())]
                .as_bool()
                .unwrap_or(false);
                let distance = if (action == "jog-plus") != inverted {
                    self.jog_step
                } else {
                    -self.jog_step
                };
                self.motion(ui, format!("SAVE_GCODE_STATE NAME=moondash_jog\nG91\nG0 {argument}{distance} F{}\nRESTORE_GCODE_STATE NAME=moondash_jog", if argument == "Z" { 600 } else { 3600 }));
            }
            "z-plus" | "z-minus" => self.script(
                ui,
                format!(
                    "SET_GCODE_OFFSET Z_ADJUST={} MOVE=1",
                    if action == "z-plus" {
                        "0.025"
                    } else {
                        "-0.025"
                    }
                ),
            ),
            "heater" | "temperature-fan" if tools::public_device(argument) => {
                let (title, icon) = if action == "temperature-fan" {
                    (
                        argument
                            .strip_prefix("temperature_fan ")
                            .unwrap_or(argument),
                        "fan",
                    )
                } else if argument.starts_with("extruder") {
                    (argument, "printer-3d-nozzle-heat")
                } else {
                    (
                        argument.strip_prefix("heater_generic ").unwrap_or(argument),
                        "radiator",
                    )
                };
                self.dialog(ui, title, "", "temperature", action, argument);
                ui.set_dialog_icon(icons::glyph(icon));
                self.update_temperature_dialog(ui, argument);
            }
            "speed" => {
                self.edited_speed_percent = None;
                self.initial_speed_acceleration = self.speed_acceleration();
                self.dialog(ui, "", "", "speed", action, argument);
                ui.set_speed_target(self.speed_percent().unwrap_or(100));
                ui.set_speed_acceleration(
                    self.initial_speed_acceleration
                        .map(|value| value.to_string())
                        .unwrap_or_default()
                        .into(),
                );
            }
            "fan" if tools::public_device(argument) => {
                let name = argument.strip_prefix("fan_generic ").unwrap_or(argument);
                let title = name.trim_matches('_').replace('_', " ");
                let target = number(&self.object(argument)["speed"]).unwrap_or_default() * 100.;
                ui.set_fan_target(target.round().clamp(0., 100.) as i32);
                self.dialog(ui, &title, "", "fan", action, argument);
            }
            "step" | "extrude" | "retract" | "flow" | "pid" => {
                let (title, detail, initial) = match action {
                    "step" => (tr(ui, "jog_distance"), tr(ui, "millimetres"), self.jog_step),
                    "extrude" => (tr(ui, "extrude"), tr(ui, "millimetres"), 5.),
                    "retract" => (tr(ui, "retract"), tr(ui, "millimetres"), 5.),
                    "flow" => (
                        tr(ui, "extrusion_factor"),
                        tr(ui, "percent"),
                        number(&self.object("gcode_move")["extrude_factor"]).unwrap_or(1.) * 100.,
                    ),
                    _ => (
                        tr(ui, "pid_calibration"),
                        tr(
                            ui,
                            "target_temperature_in_c_klipper_will_heat_the_selected_heater",
                        ),
                        if argument == "heater_bed" { 60. } else { 200. },
                    ),
                };
                self.dialog(ui, title, detail, "number", action, argument);
                let (label, icon, unit, limit, current) = match action {
                    "pid" => {
                        let limit = self.heater_limit(argument);
                        let current = number(&self.object(argument)["temperature"])
                            .map(|temp| format!("{temp:.0}°C"))
                            .unwrap_or_else(|| "--°C".into());
                        (
                            title,
                            if argument == "heater_bed" {
                                "radiator"
                            } else {
                                "printer-3d-nozzle-heat"
                            },
                            "°C",
                            format!("{limit:.0}°C"),
                            current,
                        )
                    }
                    "flow" => (
                        title,
                        "speedometer-medium",
                        "%",
                        String::new(),
                        format!("{initial:.0}%"),
                    ),
                    _ => (title, "printer-3d", " mm", String::new(), String::new()),
                };
                ui.set_dialog_title(label.into());
                ui.set_dialog_icon(icons::glyph(icon));
                ui.set_dialog_unit(unit.into());
                ui.set_dialog_current(current.into());
                ui.set_dialog_limit(limit.into());

                ui.set_dialog_value(
                    format!("{initial:.2}")
                        .trim_end_matches('0')
                        .trim_end_matches('.')
                        .into(),
                );
            }
            "macro" => self.dialog(
                ui,
                tr(ui, "run_macro_question"),
                argument,
                "confirm",
                action,
                argument,
            ),
            "shortcut" => {
                if let Some(shortcut) = array(&self.config["shortcutbuttons"])
                    .iter()
                    .find(|item| item["name"].as_str() == Some(argument))
                {
                    let key = if shortcut_active(&self.status, shortcut) {
                        "macro_active"
                    } else {
                        "macro_inactive"
                    };
                    if let Some(script) = shortcut[key]
                        .as_str()
                        .filter(|script| !script.is_empty())
                        .or(shortcut["macro_inactive"].as_str())
                    {
                        self.script(ui, script);
                    }
                }
            }
            "exclude" => self.dialog(
                ui,
                tr(ui, "skip_object_question"),
                argument,
                "confirm",
                action,
                argument,
            ),
            "afc-reset" => self.script(ui, "AFC_CLEAR_MESSAGE"),
            "mesh-info" => {
                let mesh = self.object("bed_mesh");
                let matrix = array(&mesh["mesh_matrix"])
                    .iter()
                    .map(|line| {
                        array(line)
                            .iter()
                            .filter_map(number)
                            .map(|value| format!("{value:+.3}"))
                            .collect::<Vec<_>>()
                            .join("  ")
                    })
                    .collect::<Vec<_>>()
                    .join("\n");
                self.dialog(
                    ui,
                    tr(ui, "bed_mesh"),
                    if matrix.is_empty() {
                        tr(ui, "no_active_mesh")
                    } else {
                        &matrix
                    },
                    "info",
                    "",
                    "",
                );
            }
            "mesh-load" => {
                self.script(ui, format!("BED_MESH_PROFILE LOAD={}", gcode_arg(argument)))
            }
            "mesh-calibrate" | "mesh-clear" | "mesh-remove" | "save-printer"
            | "restart-klipper" | "restart-firmware" | "reboot" | "shutdown"
            | "restart-service" => {
                let title = match action {
                    "mesh-calibrate" => tr(ui, "calibrate_bed_mesh_question"),
                    "mesh-clear" => tr(ui, "clear_bed_mesh_question"),
                    "mesh-remove" => tr(ui, "remove_profile_question"),
                    "save-printer" => tr(ui, "save_configuration_and_restart_klipper_question"),
                    "restart-klipper" => tr(ui, "restart_klipper_question"),
                    "restart-firmware" => tr(ui, "restart_firmware_question"),
                    "reboot" => tr(ui, "reboot_host_question"),
                    "shutdown" => tr(ui, "shut_down_host_question"),
                    _ => tr(ui, "restart_moondash_service_question"),
                };
                self.dialog(ui, title, argument, "confirm", action, argument);
            }
            "update-refresh" => self.request_updates(ui, UpdateRequest::Refresh),
            "update-info" => self.show_update_info(ui, argument, false),
            "update" if self.can_install_update(ui, false, argument) => {
                self.show_update_info(ui, argument, true);
            }
            // Confirmed in the details dialog.
            "update-confirm" if ui.get_update_dialog() == "confirm" => {
                fade_dialog_out(ui);
                ui.set_update_dialog("".into());
                self.install_update(ui, false, argument);
            }
            "update-dismiss-error" => ui.set_update_error("".into()),
            "update-close" if !self.update_install_active() => {
                fade_dialog_out(ui);
                ui.set_update_dialog("".into());
            }
            "update-all" if self.can_install_update(ui, true, argument) => {
                // One line per service with its version change.
                let detail = self
                    .update_services()
                    .filter(|(_, service)| updates::installable(service))
                    .map(|(key, service)| {
                        let name = updates::name(key, service);
                        let current = updates::current_version(service);
                        let remote = updates::remote_version(service);
                        if updates::is_system(service) || current.is_empty() || remote.is_empty() {
                            name.to_owned()
                        } else {
                            format!("{name}: {current} → {remote}")
                        }
                    })
                    .collect::<Vec<_>>()
                    .join("\n");
                self.dialog(
                    ui,
                    tr(ui, "install_updates_question"),
                    &detail,
                    "confirm",
                    action,
                    argument,
                );
            }
            "wifi-on" | "wifi-off" | "wifi-scan" | "wifi-forget" | "wired-on" | "wired-off" => {
                self.network_action(ui, action, argument, "");
            }
            "wifi-saved" | "wifi-hidden"
                if matches!(ui.get_network_job().as_str(), "" | "network") =>
            {
                fade_dialog_out(ui);
                ui.set_network_ssid("".into());
                ui.set_network_password("".into());
                ui.set_network_dialog(
                    if action == "wifi-saved" {
                        "saved"
                    } else {
                        "hidden"
                    }
                    .into(),
                );
            }
            "wifi-connect" if ui.get_network_job().is_empty() => {
                let wifi = &self.network["wifi"];
                let saved = array(&wifi["savedNetworks"])
                    .iter()
                    .any(|item| item["ssid"].as_str() == Some(argument));
                let secured = array(&wifi["scannedNetworks"])
                    .iter()
                    .find(|item| item["ssid"].as_str() == Some(argument))
                    .is_some_and(|item| item["secured"].as_bool() == Some(true));
                if secured && !saved {
                    ui.set_network_ssid(argument.into());
                    ui.set_network_password("".into());
                    ui.set_network_password_title(
                        tr(ui, "connect_to_ssid").replace("{ssid}", argument).into(),
                    );
                    fade_dialog_out(ui);
                    ui.set_network_dialog("password".into());
                } else {
                    self.network_action(ui, action, argument, "");
                }
            }
            "wifi-submit" => {
                let ssid = ui.get_network_ssid();
                let password = ui.get_network_password();
                match ui.get_network_dialog().as_str() {
                    "hidden" if !ssid.is_empty() => {
                        self.network_action(
                            ui,
                            "wifi-hidden-password",
                            ssid.as_str(),
                            password.as_str(),
                        );
                    }
                    "password" if !ssid.is_empty() && !password.is_empty() => {
                        self.network_action(ui, "wifi-connect", ssid.as_str(), password.as_str());
                    }
                    _ => {}
                }
            }
            "wifi-close" => {
                let job = ui.get_network_job();
                if job.is_empty() || job == "network" || job == "wifi-scan" {
                    let back = if ui.get_network_dialog() == "password" {
                        "scan"
                    } else {
                        ""
                    };
                    fade_dialog_out(ui);
                    ui.set_network_dialog(back.into());
                    ui.set_network_password("".into());
                    ui.set_network_ssid("".into());
                    ui.set_keyboard_target("".into());
                }
            }
            "network-dismiss-error" => {
                fade_dialog_out(ui);
                ui.set_network_error("".into());
            }
            "sleep" => {
                if std::env::var_os("WAYLAND_DISPLAY").is_some() {
                    self.manual_sleep.store(true, Ordering::Relaxed);
                } else {
                    ui.set_message(tr(ui, "display_power_control_requires_wayland").into());
                }
            }
            _ => {}
        }
    }

    fn apply_picked_color(&mut self, ui: &Moondash, action: &str, argument: &str, value: &str) {
        let Some(color) = theme::parse_rgb(value) else {
            return;
        };
        if action == "theme-color" && matches!(argument, "primary" | "secondary") {
            let hex = format!("#{color:06X}");
            match self.save_setting(ui, &format!("styling.{argument}"), &hex) {
                Ok(()) => {
                    fade_dialog_out(ui);
                    ui.set_dialog_mode("".into());
                }
                Err(error) => ui.set_dialog_detail(error.into()),
            }
        } else if action == "afc-color" {
            self.afc_color_picked(ui, color);
        }
    }

    fn submit(&mut self, ui: &Moondash, input: &str, _queue: bool) {
        let action = self.dialog.action.clone();
        let argument = self.dialog.argument.clone();
        let value = input.trim();

        if ui.get_dialog_mode() == "speed" {
            self.save_speed_settings(ui);
            return;
        }
        if ui.get_dialog_mode() == "temperature" {
            self.set_temperature(ui, &argument, value);
            return;
        }
        if ui.get_dialog_mode() == "fan" {
            self.set_fan(ui, &argument, value);
            return;
        }
        if ui.get_dialog_mode() == "number" {
            let limit = match action.as_str() {
                "step" | "extrude" | "retract" => 100.,
                "flow" => 500.,
                "pid" => self.heater_limit(&argument),
                _ => return,
            };
            let minimum = match action.as_str() {
                "step" | "extrude" | "retract" | "flow" => 0.01,
                "pid" => 1.,
                _ => 0.,
            };
            let Some(number) = value
                .parse::<f64>()
                .ok()
                .filter(|number| (minimum..=limit).contains(number))
            else {
                let message = tr(ui, "number_range")
                    .replace("{minimum}", &minimum.to_string())
                    .replace("{maximum}", &limit.to_string());
                ui.set_dialog_detail(message.into());
                return;
            };
            self.submit_number(ui, &action, &argument, number);
            fade_dialog_out(ui);
            ui.set_dialog_mode("".into());
            return;
        }

        match action.as_str() {
            "file-filter" => {
                self.filter = value.into();
                ui.set_filter(value.into());
                ui.set_file_page(0);
                self.render_rows(ui);
            }
            "theme-color" | "afc-color" => {
                self.apply_picked_color(ui, &action, &argument, value);
                return;
            }
            "config-edit" if argument == "websocket.ip" => {
                if moonraker::endpoint(value).is_err() || value.contains(['\n', '\r']) {
                    ui.set_dialog_detail(tr(ui, "enter_a_valid_value").into());
                    return;
                }
                self.change_setting(ui, &argument, value);
            }
            "cancel" => self.call(ui, "printer.print.cancel", json!({}), "cancel"),
            "queue-start" => self.call(ui, "server.job_queue.start", json!({}), "queue"),
            "queue-remove" => self.call(
                ui,
                "server.job_queue.delete_job",
                json!({"job_ids": [argument]}),
                "queue",
            ),
            "disable-motors" => self.motion(ui, "M84"),
            "macro" => self.script(ui, argument),
            "exclude" => self.script(ui, format!("EXCLUDE_OBJECT NAME={}", gcode_arg(&argument))),
            "mesh-calibrate" => self.script(ui, "BED_MESH_CALIBRATE"),
            "mesh-clear" => self.script(ui, "BED_MESH_CLEAR"),
            "mesh-remove" => self.script(
                ui,
                format!("BED_MESH_PROFILE REMOVE={}", gcode_arg(&argument)),
            ),
            "save-printer" => self.script(ui, "SAVE_CONFIG"),
            "reboot" | "shutdown" => self.host_power(&action, "host-power"),
            "restart-klipper" | "restart-firmware" => {
                if let Some((method, tag)) = power_request(&action) {
                    self.call(ui, method, json!({}), tag);
                }
            }
            "restart-service" => {
                if let Err(error) = version::restart_after_package_update() {
                    ui.set_message(error.into());
                }
            }
            "update" | "update-all" => self.install_update(ui, action == "update-all", &argument),
            _ => {}
        }
        fade_dialog_out(ui);
        ui.set_dialog_mode("".into());
    }

    fn submit_number(&mut self, ui: &Moondash, action: &str, argument: &str, value: f64) {
        let name = argument.split_once(' ').map_or(argument, |(_, name)| name);
        let script = match action {
            "step" => {
                self.change_jog_step(value);
                self.render_rows(ui);
                return;
            }
            "extrude" | "retract" => {
                let movement = if action == "extrude" { value } else { -value };
                format!(
                    "SAVE_GCODE_STATE NAME=moondash_extrude\nM83\nG1 E{movement} F240\nRESTORE_GCODE_STATE NAME=moondash_extrude"
                )
            }
            "flow" => {
                self.script_with_changes(
                    ui,
                    format!("M221 S{value}"),
                    vec![self.flow_change(value, 3)],
                );
                return;
            }
            "pid" => format!(
                "PID_CALIBRATE HEATER={} TARGET={}",
                gcode_arg(name),
                value.round()
            ),
            _ => return,
        };
        self.script(ui, script);
    }

    fn persist_config(&mut self, ui: &Moondash, text: &str) -> Result<(), String> {
        config::parse(text)?;
        save_config(&self.config_path, text).map_err(|error| error.to_string())?;
        self.load_config(ui, true);
        log::info!(target: "moondash::config", "configuration saved");
        Ok(())
    }

    fn save_setting(&mut self, ui: &Moondash, path: &str, value: &str) -> Result<(), String> {
        let (section, key) = path.split_once('.').ok_or(tr(ui, "invalid_setting_path"))?;
        let existing = match fs::read_to_string(&self.config_path) {
            Ok(text) => text.into(),
            Err(error) if error.kind() == io::ErrorKind::NotFound => ui.get_config_text(),
            Err(error) => return Err(error.to_string()),
        };
        let previous_config = config::parse(&existing).unwrap_or_else(|_| self.config.clone());
        let previous = activity::setting_value(path, &previous_config);
        let text = config::with_value(existing.as_str(), section, key, value);
        self.persist_config(ui, &text)?;
        if self.config[section][key] != previous_config[section][key] {
            let label = activity::setting_name(path);
            if let Some(current) = activity::setting_value(path, &self.config) {
                Change::new(format!("{label} ({path})"), previous, current).record();
            } else {
                log::info!(target: "moondash::settings", "Changed {label} ({path})");
            }
        }
        Ok(())
    }

    /// Hands the configured orientation to the compositor when it changed. Upright is
    /// not forced at startup, so a desktop session keeps its own output setup.
    fn apply_rotation(&mut self) {
        // Keep output changes and Labwc calibration reloads in the same order.
        // The reply picks up any newer setting saved while the worker was busy.
        if self.rotation_in_flight {
            return;
        }
        let degrees = wayland_output::rotation_setting(&self.config["system"]["rotation"]);
        let previous = self.applied_rotation.replace(degrees);
        if previous == Some(degrees) || (previous.is_none() && degrees == 0) {
            return;
        }
        self.rotation_in_flight = true;
        let tx = self.background.clone();
        std::thread::spawn(move || {
            let result = wayland_output::set_rotation(degrees).map(|()| Value::Null);
            if let Err(error) = &result {
                log::warn!(target: "moondash::display", "rotating the display failed: {error}");
            }
            let _ = tx.send(Background::Reply("display-rotation".into(), result));
        });
    }

    fn change_setting(&mut self, ui: &Moondash, path: &str, value: &str) {
        if let Err(error) = self.save_setting(ui, path, value) {
            ui.set_message(error.into());
        }
    }

    fn reply(&mut self, ui: &Moondash, tag: &str, reply: Result<Value, String>) {
        if tag == "network-status" {
            self.set_network_status(ui, reply.unwrap_or_default());
            return;
        }
        if let Some(action) = tag.strip_prefix("network:") {
            self.network_reply(ui, action, reply);
            return;
        }
        if self.afc_reply(ui, tag, &reply) {
            return;
        }
        if tag == "display-rotation" {
            self.rotation_in_flight = false;
            if let Err(error) = reply {
                ui.set_message(error.into());
            }
            self.apply_rotation();
            return;
        }

        match tag {
            "notification-dismissals" => {
                if let Ok(result) = reply
                    && let Some(dismissals) = result["value"].as_object()
                {
                    self.dismissed_notifications.extend(
                        dismissals
                            .iter()
                            .filter(|(id, value)| {
                                value.as_bool() == Some(true) && is_persistent_warning(id)
                            })
                            .map(|(id, _)| id.clone()),
                    );
                    self.update_notifications(ui);
                }
                return;
            }
            "notification-server-info" => {
                if let Ok(result) = reply {
                    self.moonraker_warnings = result["warnings"].clone();
                    self.update_notifications(ui);
                }
                return;
            }
            "notification-updates" => {
                if let Ok(result) = reply {
                    self.set_updates(ui, result);
                }
                return;
            }
            _ => {}
        }
        let update_request = match tag {
            "updates" => Some(UpdateRequest::Status),
            "updates-refreshed" => Some(UpdateRequest::Refresh),
            "update-finished" => Some(UpdateRequest::Install),
            _ => None,
        };
        if let Some(request) = update_request {
            self.update_reply(ui, request, reply);
            return;
        }
        if tag == "host-power" {
            if let Err(error) = reply {
                ui.set_message(error.into());
            }
            return;
        }
        if tag == "power-command" {
            ui.set_power_busy(false);
            match reply {
                Ok(_) => {
                    fade_dialog_out(ui);
                    ui.set_dialog_mode("".into());
                }
                Err(error) => ui.set_power_error(error.into()),
            }
            return;
        }
        if tag == "printer-setting" {
            ui.set_printer_setting_busy(false);
            match reply {
                Ok(_) => {
                    fade_dialog_out(ui);
                    ui.set_dialog_mode("".into());
                }
                Err(error) => ui.set_dialog_detail(error.into()),
            }
            return;
        }
        if tag == "motion" {
            self.motion_busy = false;
            ui.set_motion_busy(false);
        }
        if tag == "file-list" {
            ui.set_file_loading(false);
        }
        let mutation = matches!(
            tag,
            "file-deleted" | "file-moved" | "file-printed" | "file-queued"
        ) || tag.starts_with("folder-created:")
            || tag.starts_with("print-map:")
            || tag.starts_with("timelapse:");
        if mutation {
            ui.set_file_busy(false);
        }
        if let Some(path) = tag.strip_prefix("browse:") {
            if ui.get_folder_picker() && path == self.browsing_folder {
                ui.set_folder_picker_loading(false);
                match reply {
                    Ok(listing) => {
                        self.browse_entries = folder_entries(&listing);
                        let folders: Vec<_> = self
                            .browse_entries
                            .iter()
                            .map(|name| {
                                let path = join_path(&self.browsing_folder, name);
                                Row {
                                    active: self.invalid_folder_target(ui, &path),
                                    ..row(name.as_str(), "", "browse-folder", &path, "")
                                }
                            })
                            .collect();
                        set_model(&ui.get_folder_picker_rows(), &folders, |model| {
                            ui.set_folder_picker_rows(model)
                        });
                        self.validate_picker(ui);
                    }
                    Err(error) => ui.set_folder_picker_error(error.into()),
                }
            }
            return;
        }
        if mutation && let Err(error) = &reply {
            if ui.get_folder_picker() {
                ui.set_folder_picker_error(error.as_str().into());
            } else {
                ui.set_dialog_detail(error.as_str().into());
            }
            return;
        }

        if reply.is_err()
            && let Some(path) = tag.strip_prefix("card:")
        {
            self.file_details.insert(path.into(), Value::Null);
            self.call(
                ui,
                "server.files.thumbnails",
                json!({"filename": path}),
                format!("thumb:card:{path}"),
            );
            if self.page == "files" {
                self.update_file_card(ui, path);
            }
            return;
        }
        let result = match reply {
            Ok(result) => result,
            Err(error) => {
                if tag == "resource-history-totals" {
                    if self.resource_history_loading {
                        self.resource_history_pages.totals = Value::Null;
                        self.request_resource_history_page(ui);
                    }
                    return;
                }
                if tag == "resource-history-page" {
                    self.fail_resource_history(ui);
                    return;
                }
                if matches!(tag, "host-info" | "host-stats" | "host-storage") {
                    self.update_resources(ui);
                    return;
                }
                if tag == "webcams" {
                    self.webcams_pending = false;
                    if self.page == "settings" && self.tab == "tools" {
                        ui.set_message(error.into());
                        self.render_rows(ui);
                    }
                    return;
                }
                if tag == "pid-tune" {
                    self.pid_running = false;
                    self.pid_complete = false;
                    ui.set_message(error.into());
                    self.render_rows(ui);
                    return;
                }
                if let Some(path) = tag.strip_prefix("file:") {
                    if self.dialog.argument == path
                        && (ui.get_dialog_mode().starts_with("file-")
                            || ui.get_dialog_mode() == "print")
                    {
                        ui.set_file_dialog_loading(false);
                        self.call(
                            ui,
                            "server.files.thumbnails",
                            json!({"filename": path}),
                            format!("thumb:file:{path}"),
                        );
                    }
                } else if !tag.starts_with("preview:")
                    && !tag.starts_with("thumb:")
                    && tag != "file-history"
                    && !(tag == "queue" && self.page == "home")
                {
                    ui.set_message(error.into());
                }
                return;
            }
        };
        if let Some(path) = tag.strip_prefix("card:") {
            self.thumbnail(tag, path, &result);
            if array(&result["thumbnails"]).is_empty() {
                self.call(
                    ui,
                    "server.files.thumbnails",
                    json!({"filename": path}),
                    format!("thumb:card:{path}"),
                );
            }
            self.file_details.insert(path.to_owned(), result);
            if self.page == "files" {
                self.update_file_card(ui, path);
            }
            return;
        }
        if let Some(tag) = tag.strip_prefix("thumb:")
            && let Some((_, path)) = tag.split_once(':')
        {
            self.thumbnail(tag, path, &json!({"thumbnails": result}));
            return;
        }
        if let Some(path) = tag.strip_prefix("preview:") {
            if self.filename == path {
                self.thumbnail(tag, path, &result);
            }
            return;
        }
        if let Some(path) = tag.strip_prefix("file:") {
            if self.dialog.argument == path
                && (ui.get_dialog_mode() == "print" || ui.get_dialog_mode().starts_with("file-"))
            {
                self.metadata = result;
                self.update_print_details(ui);
                ui.set_file_dialog_loading(false);
                self.thumbnail(tag, path, &self.metadata);
                if array(&self.metadata["thumbnails"]).is_empty() {
                    self.call(
                        ui,
                        "server.files.thumbnails",
                        json!({"filename":path}),
                        format!("thumb:file:{path}"),
                    );
                }
            }
            return;
        }

        if let Some(path) = tag.strip_prefix("folder-created:") {
            ui.set_folder_create(false);
            fade_dialog_out(ui);
            ui.set_keyboard_target("".into());
            self.file_feedback(ui, tr(ui, "folder_created"));
            self.browse_to(ui, path.into());
            return;
        }
        if let Some((tool, selected)) = tag
            .strip_prefix("print-map:")
            .and_then(|tag| tag.split_once(':'))
        {
            for (key, lane) in &mut self.status {
                if let Some(name) = key.strip_prefix("AFC_stepper ")
                    && let Some(lane) = lane.as_object_mut()
                {
                    if name == selected {
                        lane.insert("map".into(), json!(tool));
                    } else if lane.get("map").and_then(Value::as_str) == Some(tool) {
                        lane.insert("map".into(), json!("NONE"));
                    }
                }
            }
            self.update_print_details(ui);
            return;
        }
        if let Some(value) = tag.strip_prefix("timelapse:") {
            let enabled = value == "on";
            if let Some(settings) = self
                .status
                .get_mut("timelapse_settings")
                .and_then(Value::as_object_mut)
            {
                settings.insert("enabled".into(), json!(enabled));
            } else {
                self.status
                    .insert("timelapse_settings".into(), json!({"enabled":enabled}));
            }
            ui.set_timelapse_enabled(enabled);
            return;
        }

        match tag {
            "file-deleted" | "file-moved" => {
                fade_dialog_out(ui);
                ui.set_dialog_mode("".into());
                let message = if tag == "file-deleted" {
                    tr(ui, "file_deleted_successfully")
                } else {
                    tr(ui, "file_moved_successfully")
                };
                self.file_feedback(ui, message);
                self.refresh(ui);
            }
            "file-printed" => {
                fade_dialog_out(ui);
                ui.set_dialog_mode("".into());
                // Follow the new print on the dashboard.
                if self.page != "home" {
                    self.navigate(ui, "home", "");
                }
            }
            "file-queued" => {
                fade_dialog_out(ui);
                ui.set_dialog_mode("".into());
                if result["queued_jobs"].is_array() {
                    self.queue = result;
                    self.update_jobs(ui);
                }
            }
            "file-list" => {
                self.file_listing = result;
                self.validate_picker(ui);
                if self.page == "files" {
                    self.render_rows(ui);
                }
            }
            "file-history" => {
                self.file_history = result;
                if self.page == "files" {
                    self.render_rows(ui);
                }
            }
            "queue" => {
                self.queue = result;
                self.update_jobs(ui);
            }
            "host-info" => {
                if self.host.is_null() {
                    self.host = json!({});
                }
                self.host["info"] = result;
            }
            "host-stats" => {
                if self.host.is_null() {
                    self.host = json!({});
                }
                self.host["stats"] = result;
                self.dev_dirty = true;
                if (self.page.as_str(), self.tab.as_str()) == ("settings", "network") {
                    self.update_network_models(ui);
                }
            }
            "host-storage" => {
                if self.host.is_null() {
                    self.host = json!({});
                }
                self.host["storage"] = result;
            }
            "resource-history-totals" => {
                if !self.resource_history_loading {
                    return;
                }
                if !self.resource_history_pages.set_totals(result) {
                    self.resource_history_pages.totals = Value::Null;
                }
                self.request_resource_history_page(ui);
            }
            "resource-history-page" => {
                if !self.resource_history_loading {
                    return;
                }
                match self.resource_history_pages.push_page(&result) {
                    Ok(true) => self.request_resource_history_page(ui),
                    Ok(false) => self.publish_resource_history(ui),
                    Err(()) => self.fail_resource_history(ui),
                }
            }
            "webcams" => {
                self.webcams_pending = false;
                if self.page == "settings" && self.tab == "tools" {
                    let previous_camera = self.selected_webcam().cloned();
                    self.webcams = webcam::cameras(&result, self.endpoint.borrow().as_str());
                    if self.selected_webcam().is_none() {
                        self.webcam_id = self.webcams.first().map(|camera| camera.id.clone());
                    }
                    if self.tool_view == "camera"
                        && previous_camera.as_ref() != self.selected_webcam()
                    {
                        ui.set_tool_image(Image::default());
                        self.refresh_webcam_image(ui);
                    }
                    self.render_rows(ui);
                }
            }
            "pid-tune" => {
                self.pid_running = false;
                self.pid_complete = true;
                self.render_rows(ui);
            }
            "gcode" | "start" | "emergency" | "pause" | "resume" | "cancel" | "restart"
            | "shutdown" | "reboot" => {}
            _ => {}
        }
        if matches!(tag, "host-info" | "host-stats" | "host-storage") {
            self.update_dashboard_stats(ui);
        }
        if matches!(tag, "queue" | "host-info" | "host-stats" | "host-storage") {
            self.render_rows(ui);
        }
    }

    fn thumbnail(&self, tag: &str, path: &str, metadata: &Value) {
        if let Some(path) = print_files::thumbnail_path(path, array(&metadata["thumbnails"])) {
            let mut segments = vec!["server", "files", "gcodes"];
            segments.extend(path.split('/'));
            if let Ok(url) = moonraker::http_endpoint(self.endpoint.borrow().as_str(), &segments) {
                self.fetch_image(tag.to_owned(), url.as_str());
            }
        }
    }

    fn fetch_image(&self, tag: String, url: &str) {
        let client = self.http.clone();
        let tx = self.background.clone();
        let url = url.to_owned();
        let image_too_large = locale::text(
            "image_too_large",
            self.config["system"]["language"].as_str() == Some("de"),
        );
        self.runtime.spawn(async move {
            let result = async {
                const MAX_IMAGE: usize = 12 * 1024 * 1024;
                let mut response = client.get(url).send().await?.error_for_status()?;
                let mut bytes = Vec::new();
                while let Some(chunk) = response.chunk().await? {
                    if bytes.len() + chunk.len() > MAX_IMAGE {
                        return Err(image_too_large.into());
                    }
                    bytes.extend_from_slice(&chunk);
                }
                Ok::<_, Box<dyn std::error::Error + Send + Sync>>(bytes)
            }
            .await
            .map_err(|error| error.to_string());
            let _ = tx.send(Background::Image(tag, result));
        });
    }

    fn background_event(&mut self, ui: &Moondash, event: Background) {
        match event {
            Background::Reply(tag, result) => self.reply(ui, &tag, result),
            Background::PiUndervoltage(active) => {
                if active {
                    log::warn!(target: "moondash::display", "Raspberry Pi undervoltage detected");
                } else {
                    log::info!(target: "moondash::display", "Raspberry Pi undervoltage cleared");
                }
                ui.set_pi_undervoltage(active);
            }
            Background::Sleeping(sleeping) => {
                log::info!(target: "moondash::display", "sleeping={sleeping}");
                // Lock while the display is off, so it wakes up on the lock screen.
                if sleeping && self.lock_mode() != "off" && !ui.get_locked() {
                    self.lock(ui);
                }
                ui.set_sleeping(sleeping);
            }
            Background::Image(tag, result) => {
                match result.and_then(|bytes| {
                    Image::load_from_data(&bytes, None).map_err(|error| format!("{error:?}"))
                }) {
                    Ok(image) if tag.strip_prefix("preview:") == Some(self.filename.as_str()) => {
                        ui.set_preview(image)
                    }
                    Ok(image)
                        if tag.strip_prefix("file:") == Some(self.dialog.argument.as_str())
                            && (ui.get_dialog_mode() == "print"
                                || ui.get_dialog_mode().starts_with("file-")) =>
                    {
                        ui.set_dialog_image(image)
                    }
                    Ok(image) if tag.starts_with("card:") => {
                        let path = &tag["card:".len()..];
                        self.file_previews.insert(path.to_owned(), image);
                        if self.page == "files" {
                            self.update_file_card(ui, path);
                        }
                    }
                    _ => {}
                }
            }
        }
    }

    fn update_network_models(&self, ui: &Moondash) {
        let wifi = &self.network["wifi"];
        ui.set_network_wifi_available(wifi.is_object());
        ui.set_network_wifi_enabled(wifi["enabled"].as_bool().unwrap_or_default());
        ui.set_network_connected_ssid(
            wifi["connectedSsid"]
                .as_str()
                .or_else(|| self.network["status"]["ssid"].as_str())
                .unwrap_or_default()
                .into(),
        );
        ui.set_network_wifi_ip(wifi["connectedIp"].as_str().unwrap_or_default().into());

        let wifi_entries = |field| {
            array(&wifi[field])
                .iter()
                .filter_map(|network| {
                    let signal = network["signalPercent"].as_u64();
                    let icon = match signal {
                        Some(80..) => "wifi-strength-4",
                        Some(60..=79) => "wifi-strength-3",
                        Some(40..=59) => "wifi-strength-2",
                        Some(20..=39) => "wifi-strength-1",
                        _ => "wifi-strength-outline",
                    };
                    Some(WifiEntry {
                        ssid: network["ssid"].as_str()?.into(),
                        signal: signal
                            .map_or_else(
                                || tr(ui, "network_none").to_owned(),
                                |signal| format!("{signal}%"),
                            )
                            .into(),
                        icon: icons::glyph(icon),
                        saved: network["saved"].as_bool().unwrap_or_default(),
                        secured: network["secured"].as_bool().unwrap_or_default(),
                    })
                })
                .collect::<Vec<_>>()
        };
        set_model(
            &ui.get_network_scanned(),
            &wifi_entries("scannedNetworks"),
            |model| ui.set_network_scanned(model),
        );
        set_model(
            &ui.get_network_saved(),
            &wifi_entries("savedNetworks"),
            |model| ui.set_network_saved(model),
        );

        let wired: Vec<_> = array(&self.network["wired"]["interfaces"])
            .iter()
            .filter_map(|interface| {
                let name = interface["interfaceName"].as_str()?;
                let active = interface["connected"].as_bool().unwrap_or_default();
                Some(Row {
                    active,
                    ..row(
                        name,
                        interface["ip"].as_str().unwrap_or("--"),
                        if active { "wired-off" } else { "wired-on" },
                        name,
                        "",
                    )
                })
            })
            .collect();
        set_model(&ui.get_network_wired(), &wired, |model| {
            ui.set_network_wired(model)
        });

        let can: Vec<_> = array(&self.network["can"]["interfaces"])
            .iter()
            .filter_map(|interface| {
                let name = interface["interfaceName"].as_str()?;
                let mut detail = Vec::new();
                if let Some(bitrate) = interface["bitrate"].as_u64() {
                    detail.push(if bitrate < 1_000 {
                        format!("{bitrate} bit/s")
                    } else {
                        format!("{:.1} kbit/s", bitrate as f64 / 1_000.)
                    });
                }
                // Traffic as Moonraker reports it (like Mainsail/Fluidd): current
                // bandwidth and the received/transmitted totals.
                let traffic = &self.host["stats"]["network"][name];
                if let Some(bandwidth) = number(&traffic["bandwidth"]) {
                    // CAN traffic is often a few hundred bytes per second.
                    detail.push(if bandwidth < 1024. {
                        format!("{:.0} B/s", bandwidth.max(0.))
                    } else {
                        format!("{}/s", display_size(bandwidth as u64))
                    });
                }
                let rx = traffic["rx_bytes"].as_u64();
                let tx = traffic["tx_bytes"].as_u64();
                if rx.is_some() || tx.is_some() {
                    let total =
                        |bytes: Option<u64>| bytes.map_or_else(|| "--".to_owned(), display_size);
                    detail.push(format!("RX {} / TX {}", total(rx), total(tx)));
                }
                Some(Row {
                    active: interface["connected"].as_bool().unwrap_or_default(),
                    ..info(
                        name,
                        if detail.is_empty() {
                            "--".to_owned()
                        } else {
                            detail.join(" · ")
                        },
                    )
                })
            })
            .collect();
        set_model(&ui.get_network_can(), &can, |model| {
            ui.set_network_can(model)
        });
    }

    fn network_reply(&mut self, ui: &Moondash, action: &str, reply: Result<Value, String>) {
        if action == "network" && ui.get_network_job() != "network" {
            return;
        }
        let target = ui.get_network_job_target();
        ui.set_network_job("".into());
        ui.set_network_job_target("".into());
        if action != "network" {
            if reply.is_ok() {
                log::info!(target: "moondash::network", "action={action} completed");
            } else {
                log::warn!(target: "moondash::network", "action={action} failed");
            }
        }
        let result = match reply {
            Ok(result) => result,
            Err(error) => {
                if action == "wifi-scan" {
                    self.network["wifi"]["scannedNetworks"] = json!([]);
                    self.update_network_models(ui);
                }
                let message =
                    if action == "wired-on" && error.to_ascii_lowercase().contains("no carrier") {
                        tr(ui, "network_wired_no_carrier")
                    } else {
                        network_error_details(&error)
                    };
                let title = match action {
                    "wired-on" => "network_wired_enable_failed",
                    "wired-off" => "network_wired_disable_failed",
                    "wifi-on" => "network_wifi_enable_failed",
                    "wifi-off" => "network_wifi_disable_failed",
                    "wifi-scan" => "network_wifi_scan_failed",
                    "wifi-forget" => "network_wifi_forget_failed",
                    "wifi-connect" | "wifi-hidden-password" => "network_wifi_connect_failed",
                    _ => "network_refresh_failed",
                };
                ui.set_network_error_title(tr(ui, title).into());
                ui.set_network_error_target(target);
                ui.set_network_error(message.into());
                return;
            }
        };
        if action == "wifi-scan" {
            self.network["wifi"]["scannedNetworks"] = result["scanned"].clone();
            self.network["wifi"]["savedNetworks"] = result["saved"].clone();
            self.update_network_models(ui);
            ui.set_network_scan_cached(result["cached"].as_bool().unwrap_or_default());
            return;
        }
        if self.network["ip"] != result["ip"] {
            let url = result["ip"].as_str().map(|ip| {
                if ip.contains(':') {
                    format!("http://[{ip}]")
                } else {
                    format!("http://{ip}")
                }
            });
            ui.set_web_qr(url.as_deref().map_or_else(Image::default, web_qr));
            ui.set_web_url(url.unwrap_or_default().into());
        }
        if self.page == "settings" && self.tab == "network" && ui.get_network_error().is_empty() {
            let errors = [
                ("wifi-error", "wi_fi"),
                ("wired-error", "wired"),
                ("can-error", "can_bus"),
            ]
            .into_iter()
            .filter(|(key, _)| result[key] != self.network[key])
            .filter_map(|(key, label)| {
                result[key]
                    .as_str()
                    .map(|error| format!("{}\n{}", tr(ui, label), network_error_details(error)))
            })
            .collect::<Vec<_>>();
            if !errors.is_empty() {
                ui.set_network_error_title(tr(ui, "network_refresh_failed").into());
                ui.set_network_error_target("".into());
                ui.set_network_error(errors.join("\n\n").into());
            }
        }
        self.network = result;
        self.update_network_models(ui);
        self.set_network_status(ui, self.network["status"].clone());

        match action {
            "wifi-connect" | "wifi-hidden-password" => {
                fade_dialog_out(ui);
                ui.set_network_dialog("".into());
                ui.set_network_password("".into());
                ui.set_network_ssid("".into());
            }
            _ => {}
        }
    }

    fn network_action(&self, ui: &Moondash, action: &str, argument: &str, password: &str) {
        let job = ui.get_network_job();
        if !ui.get_network_error().is_empty()
            || !(job.is_empty() || (job == "network" && action == "wifi-scan"))
            || (action == "network" && !ui.get_network_dialog().is_empty())
        {
            return;
        }
        if action == "wifi-scan" {
            ui.set_network_scan_cached(false);
            fade_dialog_out(ui);
            ui.set_network_dialog("scan".into());
        }
        ui.set_network_job(action.into());
        ui.set_network_job_target(argument.into());
        let (action, argument) = (action.to_owned(), argument.to_owned());
        let password = (!password.is_empty()).then(|| password.to_owned());
        let tx = self.background.clone();
        self.runtime.spawn(async move {
            let tag = format!("network:{action}");
            if action == "wifi-scan" {
                let result = network::scan_wifi_networks().await.map(|scan| json!(scan));
                let _ = tx.send(Background::Reply(tag, result));
                return;
            }
            let result = match action.as_str() {
                "network" => Ok(()),
                "wifi-on" | "wifi-off" => network::set_wifi_enabled(action == "wifi-on").await,
                "wired-on" | "wired-off" => {
                    network::set_wired_interface_enabled(argument, action == "wired-on").await
                }
                "wifi-connect" => network::connect_to_wifi(argument, password).await,
                "wifi-hidden-password" => network::connect_hidden_wifi(argument, password).await,
                "wifi-forget" => network::forget_saved_wifi(argument).await,
                _ => return,
            };
            if let Err(error) = result {
                let _ = tx.send(Background::Reply(tag, Err(error)));
                return;
            }
            let (ip, wifi, wired, can, status) = tokio::join!(
                network::get_primary_ip_address(),
                network::get_wifi_settings(),
                network::get_wired_settings(),
                network::get_canbus_settings(),
                network::get_network_status()
            );
            let data = json!({
                "ip": ip.ok(),
                "wifi-error": wifi.as_ref().err(),
                "wifi": wifi.as_ref().ok(),
                "wired-error": wired.as_ref().err(),
                "wired": wired.as_ref().ok(),
                "can-error": can.as_ref().err(),
                "can": can.as_ref().ok(),
                "status": status.ok(),
            });
            let _ = tx.send(Background::Reply(tag, Ok(data)));
        });
    }
}

fn network_error_details(error: &str) -> &str {
    match error.split_once(':') {
        Some((kind, message))
            if kind.starts_with("org.freedesktop.") && !message.trim().is_empty() =>
        {
            message.trim()
        }
        _ => error,
    }
}

fn gcode_arg(value: &str) -> String {
    if value
        .bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || b"_-#.".contains(&byte))
    {
        value.to_owned()
    } else {
        serde_json::to_string(value).unwrap_or_default()
    }
}

fn shortcut_active(status: &Map<String, Value>, shortcut: &Value) -> bool {
    let Some(config) = shortcut["active_config"]
        .as_str()
        .filter(|text| !text.trim().is_empty())
    else {
        return false;
    };
    let kind = shortcut["active_type"].as_str().unwrap_or_default();
    let (name, channel) = if kind == "led" {
        config
            .trim()
            .rsplit_once(' ')
            .map_or((config, ""), |(name, channel)| (name.trim(), channel))
    } else {
        (config.trim(), "")
    };
    let typed = format!("{kind} {name}");
    let object = status
        .iter()
        .find(|(key, _)| key.eq_ignore_ascii_case(name) || key.eq_ignore_ascii_case(&typed))
        .or_else(|| {
            status.iter().find(|(key, _)| {
                key.split_once(' ')
                    .is_some_and(|(_, suffix)| suffix.eq_ignore_ascii_case(name))
            })
        })
        .map(|(_, value)| value)
        .unwrap_or(&Value::Null);
    let numeric = |value: &Value| {
        number(value).or_else(|| {
            value
                .as_str()?
                .parse::<f64>()
                .ok()
                .filter(|value| value.is_finite())
        })
    };
    if kind == "led" {
        let Some(index) = ["red", "green", "blue", "white"]
            .iter()
            .position(|key| key.eq_ignore_ascii_case(channel))
        else {
            return false;
        };
        return numeric(&object["color_data"][0][index])
            .is_some_and(|value| value >= number(&shortcut["active_threshold"]).unwrap_or(0.5));
    }
    let fields = if matches!(kind, "fan" | "fan_generic" | "temperature_fan") {
        ["speed", "value", "state", "status"]
    } else {
        ["value", "speed", "state", "status"]
    };
    let value = fields
        .iter()
        .find_map(|key| object.get(*key))
        .unwrap_or(object);
    if matches!(
        kind,
        "fan" | "fan_generic" | "temperature_fan" | "output_pin"
    ) {
        return numeric(value).is_some_and(|value| {
            value >= number(&shortcut["active_threshold"]).unwrap_or_default()
        });
    }
    value
        .as_bool()
        .or_else(|| numeric(value).map(|value| value > 0.))
        .unwrap_or_else(|| {
            value.as_str().is_some_and(|value| {
                matches!(
                    value.trim().to_ascii_lowercase().as_str(),
                    "on" | "true" | "enabled"
                )
            })
        })
}

fn save_config(path: &Path, text: &str) -> io::Result<()> {
    use std::io::Write;
    let path = if path.is_symlink() {
        path.canonicalize()?
    } else {
        path.to_owned()
    };
    let parent = path
        .parent()
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    fs::create_dir_all(parent)?;
    let mut temp = tempfile::NamedTempFile::new_in(parent)?;
    if let Ok(metadata) = fs::metadata(&path) {
        temp.as_file().set_permissions(metadata.permissions())?;
    }
    temp.write_all(text.as_bytes())?;
    temp.as_file().sync_all()?;
    temp.persist(path)?;
    Ok(())
}

fn start_display_watcher(
    config: Arc<Mutex<Value>>,
    manual_sleep: Arc<AtomicBool>,
    tx: mpsc::Sender<Background>,
) {
    std::thread::spawn(move || {
        let mut devices = Vec::new();
        let mut scanned = Instant::now() - Duration::from_secs(10);
        let mut last_activity = Instant::now();
        let mut sleeping = false;

        loop {
            if scanned.elapsed() >= Duration::from_secs(10) {
                scanned = Instant::now();
                devices = input_idle::open_input_devices().unwrap_or_default();
            }
            let mut active = false;
            for device in &mut devices {
                if let Ok(events) = device.fetch_events() {
                    active |= events
                        .into_iter()
                        .any(|event| input_idle::is_real_input_event(event.event_type()));
                }
            }

            let (enabled, timeout, unlock, german) = config
                .lock()
                .map(|config| {
                    (
                        config["use_idle_timeout"].as_bool().unwrap_or_default(),
                        Duration::from_secs(config["idle_timeout"].as_u64().unwrap_or(900).max(1)),
                        Duration::from_millis(config["idle_unlock"].as_u64().unwrap_or(500)),
                        config["language"].as_str() == Some("de"),
                    )
                })
                .unwrap_or_default();
            if active {
                last_activity = Instant::now();
            }
            if sleeping && active {
                for _ in 0..3 {
                    if wayland_power::turn_on_displays().is_ok() {
                        sleeping = false;
                        std::thread::sleep(unlock);
                        last_activity = Instant::now();
                        let _ = tx.send(Background::Sleeping(false));
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(250));
                }
            }
            let manual = manual_sleep.swap(false, Ordering::Relaxed);
            if !sleeping && (manual || enabled && last_activity.elapsed() >= timeout) {
                if devices.is_empty() {
                    if manual {
                        let _ = tx.send(Background::Reply(
                            "display".into(),
                            Err(locale::text("no_display_wake_device", german).into()),
                        ));
                    }
                    last_activity = Instant::now();
                } else {
                    match wayland_power::turn_off_displays() {
                        Ok(()) => {
                            sleeping = true;
                            let _ = tx.send(Background::Sleeping(true));
                        }
                        Err(error) => {
                            last_activity = Instant::now();
                            let _ = tx.send(Background::Reply("display".into(), Err(error)));
                        }
                    }
                }
            }
            std::thread::sleep(if sleeping {
                Duration::from_millis(60)
            } else {
                Duration::from_millis(250)
            });
        }
    });
}

/// Fade out the dialog that is about to close: show a snapshot of the window, dialog
/// included, on top and let it dissolve over the updated UI. Call it before the
/// state change that hides the dialog. A single user action that closes several
/// dialogs only snapshots once, before the first one goes.
fn fade_dialog_out(ui: &Moondash) {
    if ui.get_dialog_visible() {
        snapshot_fade(ui);
    }
}

fn capture_transition_snapshot(ui: &Moondash) -> bool {
    if !ui.global::<Motion>().get_enabled() {
        return false;
    }
    match ui.window().take_snapshot() {
        Ok(pixels) => {
            ui.set_transition_snapshot(Image::from_rgba8(pixels));
            true
        }
        Err(error) => {
            log::debug!(target: "moondash::ui", "no transition snapshot: {error}");
            ui.set_transition_snapshot(Image::default());
            false
        }
    }
}

/// Snapshot the window and fade it out over the UI as it is about to change. Used
/// directly by Slint (`Motion.fade-out`) for popups that open and close in Slint.
fn snapshot_fade(ui: &Moondash) {
    thread_local! {
        static LAST: Cell<Option<Instant>> = const { Cell::new(None) };
    }
    if !ui.global::<Motion>().get_enabled() {
        return;
    }
    if LAST
        .get()
        .is_some_and(|last| last.elapsed() < Duration::from_millis(50))
    {
        return;
    }
    LAST.set(Some(Instant::now()));
    match ui.window().take_snapshot() {
        Ok(pixels) => {
            ui.set_dialog_fade_snapshot(Image::from_rgba8(pixels));
            ui.set_dialog_fade_serial(ui.get_dialog_fade_serial().wrapping_add(1));
        }
        Err(error) => log::debug!(target: "moondash::ui", "no dialog fade snapshot: {error}"),
    }
}

/// Label key of a confirmation's primary button, and whether the action is destructive.
fn confirm_button(action: &str) -> (&'static str, bool) {
    match action {
        "cancel" => ("stop", true),
        action if action.starts_with("queue-remove:") => ("remove", true),
        "queue-start" => ("start", false),
        "disable-motors" => ("disable", false),
        "macro" => ("run", false),
        "exclude" => ("skip", true),
        "mesh-calibrate" => ("calibrate", false),
        "mesh-clear" => ("clear", true),
        "mesh-remove" => ("remove", true),
        "save-printer" => ("save", false),
        "restart-klipper" => ("restart_klipper", false),
        "restart-firmware" => ("restart_firmware", false),
        "restart-service" => ("restart", false),
        "reboot" => ("reboot", true),
        "shutdown" => ("shut_down", true),
        "update" | "update-all" => ("update", false),
        _ => ("ok_uppercase", false),
    }
}

/// Readable text for a failed Moonraker connection; raw socket errors such as
/// "IO error: Connection refused (os error 111)" mostly mean it isn't up yet.
fn connection_reason(ui: &Moondash, address: &str, reason: &str) -> String {
    let lower = reason.to_ascii_lowercase();
    let key = if lower.contains("connection refused") {
        "moonraker_not_running"
    } else if lower.contains("timed out") || lower.contains("stopped responding") {
        "moonraker_not_responding"
    } else {
        return reason.to_owned();
    };
    tr(ui, key).replace("{address}", address)
}

/// Fake print for trying the print UI without the printer: a 10-minute, 20-layer job
/// that loops. It only rewrites the status Moondash displays; nothing is sent.
struct Simulation {
    started: Instant,
    paused: Option<Instant>,
    paused_for: Duration,
    refreshed: Instant,
    stopped: bool,
}

impl Simulation {
    const FILE: &str = "moondash_simulation.gcode";
    const LENGTH: f64 = 600.;
    const LAYERS: u64 = 20;

    fn new() -> Self {
        Self {
            started: Instant::now(),
            paused: None,
            paused_for: Duration::ZERO,
            refreshed: Instant::now(),
            stopped: false,
        }
    }

    fn elapsed(&self) -> f64 {
        let now = self.paused.unwrap_or_else(Instant::now);
        (now.duration_since(self.started)
            .saturating_sub(self.paused_for))
        .as_secs_f64()
            % Self::LENGTH
    }

    fn due(&self) -> bool {
        self.refreshed.elapsed() >= Duration::from_secs(1)
    }

    /// Handle a print control call in place of the printer. Returns false for calls
    /// that should still go to Moonraker.
    fn control(&mut self, method: &str) -> bool {
        match method {
            "printer.print.pause" => {
                self.paused.get_or_insert_with(Instant::now);
            }
            "printer.print.resume" => {
                if let Some(paused) = self.paused.take() {
                    self.paused_for += paused.elapsed();
                }
            }
            "printer.print.cancel" | "printer.emergency_stop" => self.stopped = true,
            _ => return false,
        }
        // Show the new state right away instead of on the next refresh.
        self.refreshed = Instant::now() - Duration::from_secs(1);
        true
    }

    fn patch(&self, status: &mut Map<String, Value>) {
        let elapsed = self.elapsed();
        let progress = elapsed / Self::LENGTH;
        let layer = ((progress * Self::LAYERS as f64) as u64 + 1).min(Self::LAYERS);
        let state = if self.paused.is_some() {
            "paused"
        } else {
            "printing"
        };
        status.insert(
            "print_stats".into(),
            json!({
                "state": state,
                "filename": Self::FILE,
                "print_duration": elapsed,
                "total_duration": elapsed,
                "info": {"current_layer": layer, "total_layer": Self::LAYERS},
            }),
        );
        status.insert(
            "display_status".into(),
            json!({
                "progress": progress,
                "message": format!("Simulated print, layer {layer} of {}", Self::LAYERS),
            }),
        );
        status.insert(
            "virtual_sdcard".into(),
            json!({"progress": progress, "is_active": state == "printing", "file_path": Self::FILE}),
        );
    }
}

/// Long date for the lock screen, e.g. "Sunday, November 29" / "Sonntag, 29. November".
fn lock_date(now: &chrono::DateTime<chrono::Local>, german: bool) -> String {
    use chrono::Datelike;
    if !german {
        return now.format("%A, %B %-d").to_string();
    }
    const DAYS: [&str; 7] = [
        "Montag",
        "Dienstag",
        "Mittwoch",
        "Donnerstag",
        "Freitag",
        "Samstag",
        "Sonntag",
    ];
    const MONTHS: [&str; 12] = [
        "Januar",
        "Februar",
        "März",
        "April",
        "Mai",
        "Juni",
        "Juli",
        "August",
        "September",
        "Oktober",
        "November",
        "Dezember",
    ];
    format!(
        "{}, {}. {}",
        DAYS[now.weekday().num_days_from_monday() as usize],
        now.day(),
        MONTHS[now.month0() as usize]
    )
}

/// Order of the rail pages and of each page's tabs, used for slide directions.
const PAGE_ORDER: [&str; 5] = ["home", "tune", "files", "settings", "debug"];
const TUNE_TABS: [&str; 5] = ["motion", "afc", "print", "objects", "queue"];
const SETTINGS_TABS: [&str; 6] = ["network", "config", "tools", "host", "shortcuts", "updates"];

/// Slide directions (page, tab) for moving between screens: a page switch slides
/// vertically in rail order (1 = from below), a tab switch on the same page
/// horizontally in tab order (1 = from the right). Unknown entries just fade.
fn slide_direction(from: (&str, &str), to: (&str, &str)) -> (i32, i32) {
    fn step(order: &[&str], from: &str, to: &str) -> i32 {
        let index = |name| order.iter().position(|entry| *entry == name);
        match (index(from), index(to)) {
            (Some(from), Some(to)) => (to as i32 - from as i32).signum(),
            _ => 0,
        }
    }
    if from.0 != to.0 {
        return (step(&PAGE_ORDER, from.0, to.0), 0);
    }
    let tabs: &[&str] = match to.0 {
        "tune" => &TUNE_TABS,
        "settings" => &SETTINGS_TABS,
        _ => &[],
    };
    (0, step(tabs, from.1, to.1))
}

#[cfg(test)]
mod tests {
    use super::{
        App, DEFAULT_CONFIG, UpdateRequest, changed_notification_entries, filament_sensor_name,
        format_speed_percent, klipper_message, listed_heater, network_error_details, row,
        slide_direction, start, update_card_row, warning_messages,
    };
    use crate::tools::public_device;
    use crate::{Moondash, Notification, NotificationLevel};
    use serde_json::{Value, json};
    use slint::{ComponentHandle, Model, ModelRc, VecModel};
    use std::{cell::RefCell, rc::Rc, time::Duration};

    fn update_test_app() -> (tempfile::TempDir, tokio::runtime::Runtime, Moondash, App) {
        i_slint_backend_testing::init_no_event_loop();
        let directory = tempfile::tempdir().unwrap();
        let config_path = directory.path().join("moondash.cfg");
        std::fs::write(&config_path, DEFAULT_CONFIG).unwrap();
        let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let ui = Moondash::new().unwrap();
        let app = start(&ui, config_path, runtime.handle().clone()).unwrap();
        (directory, runtime, ui, app)
    }

    #[test]
    fn external_update_progress_tracks_matching_process_across_status_replies() {
        let (_directory, _runtime, ui, app) = update_test_app();
        let mut state = app._state.borrow_mut();

        state.update_event(
            &ui,
            &json!({"proc_id": 9, "complete": true, "message": "already done"}),
        );
        assert_eq!(ui.get_update_dialog().as_str(), "");

        state.update_event(
            &ui,
            &json!({
                "proc_id": 41,
                "application": "Moonraker",
                "message": "starting update",
                "complete": false,
            }),
        );
        assert_eq!(state.external_update, Some(41));
        assert_eq!(ui.get_update_dialog().as_str(), "progress");
        assert_eq!(ui.get_update_application().as_str(), "Moonraker");
        assert!(ui.get_update_busy());
        assert_eq!(ui.get_update_dialog_messages().row_count(), 1);
        state.action(&ui, "update-close", "");
        assert_eq!(ui.get_update_dialog().as_str(), "progress");

        state.update_request = Some(UpdateRequest::Status);
        state.update_reply(&ui, UpdateRequest::Status, Ok(json!({"version_info": {}})));
        assert_eq!(state.external_update, Some(41));
        assert!(ui.get_update_busy());

        state.update_event(
            &ui,
            &json!({
                "proc_id": 42,
                "application": "Klipper",
                "message": "unrelated completion",
                "complete": true,
            }),
        );
        assert_eq!(state.external_update, Some(41));
        assert_eq!(ui.get_update_dialog_messages().row_count(), 1);

        state.update_event(
            &ui,
            &json!({
                "proc_id": 41,
                "application": "Moonraker",
                "message": "finished update",
                "complete": true,
            }),
        );
        assert_eq!(state.external_update, None);
        assert!(!ui.get_update_busy());
        assert_eq!(ui.get_update_installing().as_str(), "");
        assert_eq!(ui.get_update_dialog_messages().row_count(), 3);
    }

    #[test]
    fn external_update_errors_and_disconnects_finish_progress_safely() {
        let (_directory, _runtime, ui, app) = update_test_app();
        let mut state = app._state.borrow_mut();
        state.update_event(
            &ui,
            &json!({
                "proc_id": 51,
                "application": "Moonraker",
                "message": "ERROR: update failed",
                "complete": false,
            }),
        );
        state.update_event(
            &ui,
            &json!({"proc_id": 51, "application": "Moonraker", "complete": true}),
        );
        assert_eq!(state.external_update, None);
        assert!(!ui.get_update_progress_error().is_empty());
        assert_eq!(ui.get_update_dialog_messages().row_count(), 1);

        state.update_event(
            &ui,
            &json!({
                "proc_id": 52,
                "application": "Klipper",
                "message": "starting update",
                "complete": false,
            }),
        );
        state.online = true;
        state.event(
            &ui,
            crate::moonraker::Event::Disconnected("test disconnect".into()),
        );
        assert_eq!(state.external_update, None);
        assert!(
            ui.get_update_progress_error()
                .as_str()
                .contains("disconnect")
        );
        assert_eq!(ui.get_update_installing().as_str(), "");
    }

    #[test]
    fn local_update_broadcasts_remain_owned_by_the_rpc_reply() {
        let (_directory, _runtime, ui, app) = update_test_app();
        let mut state = app._state.borrow_mut();
        state.update_request = Some(UpdateRequest::Install);
        state.begin_update_progress(&ui, "moonraker", "", false);
        state.update_event(
            &ui,
            &json!({
                "proc_id": 61,
                "application": "Moonraker",
                "message": "update output",
                "complete": true,
            }),
        );
        assert!(state.update_request == Some(UpdateRequest::Install));
        assert_eq!(state.external_update, None);
        assert_eq!(ui.get_update_installing().as_str(), "moonraker");

        state.update_reply(&ui, UpdateRequest::Install, Ok(Value::Null));
        assert!(state.update_request.is_none());
        assert_eq!(ui.get_update_installing().as_str(), "");
        assert_eq!(ui.get_update_dialog_messages().row_count(), 2);
    }

    #[test]
    fn card_replies_update_only_the_matching_file_row() {
        let model = ModelRc::new(VecModel::from(vec![
            row("first", "", "file", "first.gcode", ""),
            row("second", "", "file", "second.gcode", ""),
        ]));

        assert!(update_card_row(
            &model,
            "second.gcode",
            Some("12m".into()),
            Some(false),
            None,
        ));

        let rows: Vec<_> = model.iter().collect();
        assert_eq!(rows[0].detail, "");
        assert_eq!(rows[1].detail, "12m");
        assert!(!rows[1].active);
    }

    #[test]
    fn rotation_reflows_navigation_and_preserves_the_file_page() {
        use slint::{
            LogicalPosition, LogicalSize,
            platform::{PointerEventButton, WindowEvent},
        };

        let (_directory, _runtime, ui, _app) = update_test_app();
        ui.global::<super::Motion>().set_enabled(false);
        ui.set_connected_once(true);
        let window = ui.window();
        let tap = |x, y| {
            let position = LogicalPosition::new(x, y);
            let button = PointerEventButton::Left;
            window.dispatch_event(WindowEvent::PointerMoved { position });
            window.dispatch_event(WindowEvent::PointerPressed { position, button });
            window.dispatch_event(WindowEvent::PointerReleased { position, button });
        };

        window.set_size(LogicalSize::new(800.0, 480.0));
        tap(29.0, 240.0);
        assert_eq!(ui.get_page(), "files");
        assert_eq!((ui.get_file_columns(), ui.get_file_rows()), (4, 3));
        ui.set_file_page(2);
        window.set_size(LogicalSize::new(480.0, 800.0));
        assert_eq!(ui.get_file_page(), 2);
        assert_eq!((ui.get_file_columns(), ui.get_file_rows()), (3, 4));
        ui.set_file_columns_config(2);
        ui.set_file_rows_config(5);
        assert_eq!((ui.get_file_columns(), ui.get_file_rows()), (2, 5));

        tap(335.0, 770.0);
        assert_eq!(ui.get_page(), "settings");
        tap(400.0, 30.0);
        tap(400.0, 320.0);
        assert_eq!(ui.get_tab(), "updates");
        window.set_size(LogicalSize::new(800.0, 480.0));
        assert_eq!(ui.get_tab(), "updates");
        tap(29.0, 60.0);
        assert_eq!(ui.get_page(), "home");

        window.set_size(LogicalSize::new(480.0, 800.0));
        ui.set_printing(true);
        ui.set_print_name("part.gcode".into());
        ui.set_ready(true);
        ui.set_notifications(Default::default());
        ui.set_message("Check filament".into());
        let actions = Rc::new(RefCell::new(Vec::new()));
        ui.on_action({
            let actions = actions.clone();
            move |action, _| actions.borrow_mut().push(action.to_string())
        });
        // The notification is the first touch target on the dashboard.
        tap(449.0, 32.0);
        ui.set_message("".into());
        tap(60.0, 38.0);
        tap(55.0, 699.0);
        tap(430.0, 770.0);
        assert_eq!(
            &*actions.borrow(),
            &["dismiss", "heater", "pause", "emergency"]
        );

        tap(145.0, 770.0);
        assert_eq!(ui.get_page(), "tune");
        ui.set_printing(false);
        ui.set_ready(true);
        ui.set_has_tilt(true);
        ui.set_has_qgl(true);
        tap(196.0, 512.0);
        assert_eq!(actions.borrow().last().map(String::as_str), Some("home"));
    }

    #[test]
    fn print_file_grid_swipes_change_pages_without_selecting_cards() {
        use slint::{
            LogicalPosition, LogicalSize,
            platform::{PointerEventButton, WindowEvent},
        };

        i_slint_backend_testing::init_no_event_loop();
        let animated_ui = Moondash::new().unwrap();
        animated_ui
            .window()
            .set_size(LogicalSize::new(800.0, 480.0));
        animated_ui.set_connected_once(true);
        animated_ui.set_page("files".into());
        animated_ui.set_file_columns_config(2);
        animated_ui.set_file_rows_config(1);
        animated_ui.set_file_loading(false);
        animated_ui.set_file_page(0);
        animated_ui.set_rows(ModelRc::new(VecModel::from(
            ["first.gcode", "second.gcode", "third.gcode", "fourth.gcode"]
                .into_iter()
                .map(|filename| row(filename, "", "file", filename, ""))
                .collect::<Vec<_>>(),
        )));
        let animated_actions = Rc::new(RefCell::new(Vec::new()));
        animated_ui.on_action({
            let actions = animated_actions.clone();
            move |action, argument| {
                actions
                    .borrow_mut()
                    .push((action.to_string(), argument.to_string()));
            }
        });
        let animated_window = animated_ui.window();
        let animated_drag = |start: LogicalPosition, end: LogicalPosition| {
            animated_window.dispatch_event(WindowEvent::PointerMoved { position: start });
            animated_window.dispatch_event(WindowEvent::PointerPressed {
                position: start,
                button: PointerEventButton::Left,
            });
            animated_window.dispatch_event(WindowEvent::PointerMoved { position: end });
            animated_window.dispatch_event(WindowEvent::PointerReleased {
                position: end,
                button: PointerEventButton::Left,
            });
        };
        let animated_start = LogicalPosition::new(200.0, 280.0);
        let animated_end = LogicalPosition::new(200.0, 200.0);
        animated_drag(animated_start, animated_end);
        assert_eq!(animated_ui.get_file_page(), 0);
        assert!(animated_actions.borrow().is_empty());
        i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(300));
        assert_eq!(animated_ui.get_file_page(), 1);
        assert_eq!(
            &*animated_actions.borrow(),
            &[("file-page-next".into(), "".into())]
        );

        animated_actions.borrow_mut().clear();
        animated_drag(animated_end, animated_start);
        assert_eq!(animated_ui.get_file_page(), 1);
        animated_ui.set_file_page(0);
        i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(300));
        assert_eq!(animated_ui.get_file_page(), 0);
        assert!(animated_actions.borrow().is_empty());

        animated_drag(animated_start, animated_end);
        assert_eq!(animated_ui.get_file_page(), 0);
        animated_ui.set_rows(ModelRc::new(VecModel::from(vec![row(
            "replacement.gcode",
            "",
            "file",
            "replacement.gcode",
            "",
        )])));
        i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(300));
        assert_eq!(animated_ui.get_file_page(), 0);
        assert!(animated_actions.borrow().is_empty());
        drop(animated_ui);

        let ui = Moondash::new().unwrap();
        ui.global::<super::Motion>().set_enabled(false);
        ui.window().set_size(LogicalSize::new(800.0, 480.0));
        ui.set_connected_once(true);
        ui.set_page("files".into());
        ui.set_file_columns_config(2);
        ui.set_file_rows_config(1);
        ui.set_file_loading(false);
        ui.set_file_page(0);
        ui.set_rows(ModelRc::new(VecModel::from(
            ["first.gcode", "second.gcode", "third.gcode", "fourth.gcode"]
                .into_iter()
                .map(|filename| row(filename, "", "file", filename, ""))
                .collect::<Vec<_>>(),
        )));

        let actions = Rc::new(RefCell::new(Vec::new()));
        ui.on_action({
            let actions = actions.clone();
            move |action, argument| {
                actions
                    .borrow_mut()
                    .push((action.to_string(), argument.to_string()));
            }
        });

        let window = ui.window();
        let drag = |start: LogicalPosition, end: LogicalPosition| {
            window.dispatch_event(WindowEvent::PointerMoved { position: start });
            window.dispatch_event(WindowEvent::PointerPressed {
                position: start,
                button: PointerEventButton::Left,
            });
            window.dispatch_event(WindowEvent::PointerMoved { position: end });
            window.dispatch_event(WindowEvent::PointerReleased {
                position: end,
                button: PointerEventButton::Left,
            });
        };
        let card = LogicalPosition::new(200.0, 280.0);
        let card_up = LogicalPosition::new(200.0, 200.0);
        let card_short = LogicalPosition::new(200.0, 260.0);
        let card_right = LogicalPosition::new(280.0, 280.0);
        let gap = LogicalPosition::new(425.0, 280.0);
        let gap_up = LogicalPosition::new(425.0, 200.0);

        drag(card, card_up);
        assert_eq!(ui.get_file_page(), 1);
        assert_eq!(&*actions.borrow(), &[("file-page-next".into(), "".into())]);

        actions.borrow_mut().clear();
        drag(card_up, card);
        assert_eq!(ui.get_file_page(), 0);
        assert_eq!(
            &*actions.borrow(),
            &[("file-page-previous".into(), "".into())]
        );

        actions.borrow_mut().clear();
        drag(card_up, card);
        assert_eq!(ui.get_file_page(), 0);
        assert!(actions.borrow().is_empty());

        drag(card, card_short);
        assert_eq!(ui.get_file_page(), 0);
        assert!(actions.borrow().is_empty());

        drag(card, card_right);
        assert_eq!(ui.get_file_page(), 0);
        assert!(actions.borrow().is_empty());

        window.dispatch_event(WindowEvent::PointerMoved { position: card });
        window.dispatch_event(WindowEvent::PointerPressed {
            position: card,
            button: PointerEventButton::Left,
        });
        window.dispatch_event(WindowEvent::PointerReleased {
            position: card,
            button: PointerEventButton::Left,
        });
        assert_eq!(&*actions.borrow(), &[("file".into(), "first.gcode".into())]);

        actions.borrow_mut().clear();
        drag(gap, gap_up);
        assert_eq!(ui.get_file_page(), 1);
        assert_eq!(&*actions.borrow(), &[("file-page-next".into(), "".into())]);

        actions.borrow_mut().clear();
        drag(gap, gap_up);
        assert_eq!(ui.get_file_page(), 1);
        assert!(actions.borrow().is_empty());
    }

    #[test]
    fn action_callback_renders_and_dismisses_sample_notifications_headlessly() {
        i_slint_backend_testing::init_no_event_loop();
        let directory = tempfile::tempdir().unwrap();
        let config_path = directory.path().join("moondash.cfg");
        std::fs::write(
            &config_path,
            format!("{DEFAULT_CONFIG}[dev]\ndebug: true\n"),
        )
        .unwrap();
        let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let ui = Moondash::new().unwrap();
        let _app = start(&ui, config_path, runtime.handle().clone()).unwrap();

        ui.invoke_action("dev-test-notifications".into(), "".into());
        let notifications = ui.get_notifications();
        let samples = (0..notifications.row_count())
            .filter_map(|index| notifications.row_data(index))
            .filter(|notification| notification.id.as_str().starts_with("dev_notification_"))
            .collect::<Vec<_>>();
        assert_eq!(
            samples
                .iter()
                .map(|notification| notification.id.to_string())
                .collect::<Vec<_>>(),
            [
                "dev_notification_sample",
                "dev_notification_ready",
                "dev_notification_camera",
                "dev_notification_update",
            ]
        );
        assert_eq!(
            samples[0].entry.detail.as_str(),
            "AFC simulation\nLane 1 failed to home. Check the filament path and try again."
        );
        assert_eq!(samples[1].level, NotificationLevel::Success);
        assert_eq!(samples[2].level, NotificationLevel::Warning);
        assert_eq!(samples[3].level, NotificationLevel::Info);

        ui.invoke_action(
            "dismiss-notification".into(),
            "dev_notification_sample".into(),
        );
        assert!(
            (0..ui.get_notifications().row_count())
                .filter_map(|index| ui.get_notifications().row_data(index))
                .all(|notification| notification.id.as_str() != "dev_notification_sample")
        );
    }

    #[test]
    fn network_error_details_remove_the_dbus_error_name() {
        assert_eq!(
            network_error_details(
                "org.freedesktop.NetworkManager.UnknownConnection: Device has no carrier"
            ),
            "Device has no carrier"
        );
        assert_eq!(
            network_error_details("Connection failed: timed out"),
            "Connection failed: timed out"
        );
    }

    #[test]
    fn slide_direction_follows_rail_and_tab_order() {
        assert_eq!(
            slide_direction(("home", ""), ("settings", "network")),
            (1, 0)
        );
        assert_eq!(slide_direction(("files", ""), ("tune", "motion")), (-1, 0));
        assert_eq!(
            slide_direction(("settings", "network"), ("settings", "updates")),
            (0, 1)
        );
        assert_eq!(
            slide_direction(("tune", "print"), ("tune", "motion")),
            (0, -1)
        );
        assert_eq!(
            slide_direction(("tune", "print"), ("tune", "print")),
            (0, 0)
        );
        assert_eq!(
            slide_direction(("settings", "network"), ("settings", "mystery")),
            (0, 0)
        );
    }

    #[test]
    fn underscore_prefix_hides_printer_devices() {
        assert!(listed_heater("heater_bed"));
        assert!(listed_heater("heater_generic chamber_heater"));
        assert!(!listed_heater("heater_generic _chamber"));
        assert!(!listed_heater("extruder _private"));
        assert!(public_device("fan"));
        for class in [
            "fan_generic",
            "heater_fan",
            "controller_fan",
            "temperature_fan",
            "temperature_sensor",
        ] {
            assert!(!public_device(&format!("{class} _private")));
            assert!(public_device(&format!("{class} chamber_sensor")));
        }
        for class in ["filament_switch_sensor", "filament_motion_sensor"] {
            assert_eq!(filament_sensor_name(&format!("{class} _private")), None);
            assert_eq!(
                filament_sensor_name(&format!("{class} runout_sensor")),
                Some("runout_sensor")
            );
        }
    }

    #[test]
    fn afc_notifications_read_the_level_from_the_message_object() {
        use crate::NotificationLevel::{Error, Info, Success, Warning};
        for (kind, expected) in [
            ("error", Error),
            ("Warning", Warning),
            ("INFO", Info),
            ("success", Success),
            ("", Error),
        ] {
            let afc = json!({"message": {"type": kind, "message": " Lane 1 "}});
            assert_eq!(super::afc_notification(&afc), Some(("Lane 1", expected)));
        }
        assert_eq!(super::afc_notification(&json!({"message": " "})), None);
    }

    #[test]
    fn notification_logs_include_new_entries_but_not_unchanged_rows() {
        let notifications = [notification(
            "moonraker-warning/motor temperature",
            NotificationLevel::Warning,
            "Moonraker",
            "Motor temperature is high",
            "",
        )];

        let added = changed_notification_entries(&[], &notifications);
        assert_eq!(added.len(), 1);
        assert_eq!(added[0].source, "moonraker-warning");
        assert_eq!(added[0].severity, "warning");
        assert_eq!(added[0].title, "Moonraker");
        assert_eq!(added[0].detail, "Motor temperature is high");
        assert!(changed_notification_entries(&notifications, &notifications).is_empty());
    }

    #[test]
    fn notification_logs_repeat_when_severity_or_detail_changes() {
        let previous = [notification(
            "klipper-warning/heater",
            NotificationLevel::Warning,
            "Klipper",
            "Heater warning",
            "",
        )];
        let changed_detail = [notification(
            "klipper-warning/heater",
            NotificationLevel::Warning,
            "Klipper",
            "Heater is too hot",
            "",
        )];
        let changed_severity = [notification(
            "klipper-warning/heater",
            NotificationLevel::Error,
            "Klipper",
            "Heater warning",
            "",
        )];

        assert_eq!(
            changed_notification_entries(&previous, &changed_detail).len(),
            1
        );
        let severity_change = changed_notification_entries(&previous, &changed_severity);
        assert_eq!(severity_change.len(), 1);
        assert_eq!(severity_change[0].severity, "error");
    }

    #[test]
    fn notification_logs_ignore_presentation_only_changes() {
        let previous = [notification(
            "afc/lane",
            NotificationLevel::Info,
            "AFC",
            "Lane is ready",
            "clear",
        )];
        let mut changed_presentation = notification(
            "afc/lane",
            NotificationLevel::Info,
            "AFC",
            "Lane is ready",
            "clear differently",
        );
        changed_presentation.entry.alternate = "other-action".into();
        changed_presentation.entry.alternate_button = "Other".into();
        changed_presentation.entry.icon = "different-icon".into();
        changed_presentation.entry.active = true;

        assert!(changed_notification_entries(&previous, &[changed_presentation]).is_empty());
    }

    fn notification(
        id: &str,
        level: NotificationLevel,
        title: &str,
        detail: &str,
        button: &str,
    ) -> Notification {
        Notification {
            id: id.into(),
            level,
            entry: row(title, detail, "action", "argument", button),
        }
    }

    #[test]
    fn extracts_klipper_runtime_and_moonraker_warnings() {
        let runtime_warning = "MCU configured for 20Mhz but running at 1Mhz!";
        let klipper = json!({
            "webhooks": {"state": "ready", "state_message": "Printer is ready"},
            "configfile": {"warnings": [
                {"type": "runtime_warning", "message": runtime_warning},
                {"type": "runtime_warning", "message": runtime_warning},
            ]},
        });
        let moonraker = json!({"warnings": [" Server warning ", "", null]});

        assert_eq!(klipper_message(&klipper["webhooks"]["state_message"]), None);
        assert_eq!(
            warning_messages(&klipper["configfile"]["warnings"]).collect::<Vec<_>>(),
            [runtime_warning]
        );
        assert_eq!(
            warning_messages(&moonraker["warnings"]).collect::<Vec<_>>(),
            ["Server warning"]
        );
    }

    #[test]
    fn speed_percent_uses_truncated_thousands_above_999() {
        for (percent, expected) in [
            (999, "999%"),
            (1_000, "1k"),
            (1_099, "1.09k"),
            (1_250, "1.25k"),
            (1_266, "1.26k"),
            (1_999, "1.99k"),
        ] {
            assert_eq!(format_speed_percent(percent), expected);
        }
    }
}
