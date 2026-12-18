//! AFC (Armored Turtle filament changer): units and lanes from Klipper's status, the
//! lane actions and the AFC dialogs, following the Tauri branch (PanelAFC,
//! LaneDialogAFC, InfiniteSpoolDialogAFC, SwitchLaneDialogAFC and App.vue).

use super::{State, fade_dialog_out, gcode_arg, number, rgb, set_model, tr};
use crate::{AfcUnit, Lane, Moondash, Motion, print_files::array};
use serde_json::{Map, Value, json};
use slint::{ComponentHandle, ModelRc, VecModel};
use std::{
    collections::HashMap,
    time::{Duration, Instant},
};

/// Lane color without filament, as in the Tauri UI.
const EMPTY_COLOR: u32 = 0x434343;

/// Material choices of the Tauri lane dialog.
const MATERIALS: [&str; 7] = ["ABS", "ASA", "PETG", "PLA", "TPU", "PA", "PC"];

/// One lane as reported by Klipper.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct LaneInfo {
    pub name: String,
    /// Color shown for the lane: the configured color, or grey without filament.
    pub color: u32,
    /// The lane has a valid color set (new spools often don't).
    pub has_color: bool,
    pub has_filament: bool,
    /// Loaded into the toolhead.
    pub loaded: bool,
    pub material: String,
    pub weight: Option<f64>,
    pub map: String,
    /// Infinite Spool replacement lane, "NONE" when disabled.
    pub runout: String,
}

fn flag(value: &Value) -> bool {
    value.as_bool().unwrap_or(false)
}

/// Units with their lanes in AFC's order. Unit IDs in `AFC.units` read like
/// "Box_Turtle Turtle_1" while the Klipper object is "AFC_BoxTurtle Turtle_1".
pub(super) fn units(status: &Map<String, Value>) -> Vec<(String, Vec<LaneInfo>)> {
    let Some(root) = status.get("AFC") else {
        return Vec::new();
    };
    let steppers_of = |unit: &str| {
        status
            .iter()
            .filter(|(key, lane)| {
                key.starts_with("AFC_stepper ") && lane["unit"].as_str() == Some(unit)
            })
            .map(|(key, _)| key["AFC_stepper ".len()..].to_owned())
            .collect::<Vec<_>>()
    };
    let mut units = Vec::new();
    for full in array(&root["units"])
        .iter()
        .filter_map(Value::as_str)
        .map(str::trim)
    {
        if full.is_empty() {
            continue;
        }
        let (kind, name) = full.split_once(' ').unwrap_or(("", full));
        let normalized = kind.replace('_', "");
        let key = [
            format!("AFC_{normalized} {name}"),
            format!("AFC_{kind} {name}"),
            format!("AFC_{full}"),
        ]
        .into_iter()
        .find(|key| status.contains_key(key))
        .or_else(|| {
            status
                .keys()
                .find(|key| {
                    key.split_once(' ').is_some_and(|(prefix, rest)| {
                        rest == name
                            && prefix.strip_prefix("AFC_").is_some_and(|kind| {
                                kind.replace('_', "").eq_ignore_ascii_case(&normalized)
                            })
                    })
                })
                .cloned()
        });
        let Some(key) = key else {
            continue;
        };
        let lanes = match status[&key]["lanes"].as_array() {
            Some(lanes) => lanes
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect(),
            None => steppers_of(name),
        };
        units.push((name.to_owned(), lanes));
    }
    // Without unit objects, show all lanes as one "AFC" unit.
    if units.is_empty() {
        let lanes: Vec<String> = match root["lanes"].as_array() {
            Some(lanes) => lanes
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect(),
            None => status
                .keys()
                .filter_map(|key| key.strip_prefix("AFC_stepper "))
                .map(str::to_owned)
                .collect(),
        };
        if !lanes.is_empty() {
            units.push(("AFC".to_owned(), lanes));
        }
    }
    units
        .into_iter()
        .map(|(unit, lanes)| {
            let lanes = lanes
                .iter()
                .map(|name| lane_info(status, root, name))
                .collect();
            (unit, lanes)
        })
        .collect()
}

fn lane_info(status: &Map<String, Value>, root: &Value, name: &str) -> LaneInfo {
    let null = Value::Null;
    let lane = status.get(&format!("AFC_stepper {name}")).unwrap_or(&null);
    let has_filament = flag(&lane["load"])
        || flag(&lane["prep"])
        || flag(&lane["loaded_to_hub"])
        || flag(&lane["tool_loaded"]);
    let loaded = flag(&lane["tool_loaded"])
        || lane["status"].as_str() == Some("Tooled")
        || root["current_load"].as_str() == Some(name)
        || status.iter().any(|(key, extruder)| {
            key.starts_with("AFC_extruder ") && extruder["lane_loaded"].as_str() == Some(name)
        });
    let configured = lane["color"].as_str().and_then(crate::theme::parse_rgb);
    let text = |key: &str| {
        lane[key]
            .as_str()
            .map(str::trim)
            .unwrap_or_default()
            .to_owned()
    };
    let runout = [text("runout_lane"), text("runout")]
        .into_iter()
        .find(|runout| !runout.is_empty())
        .unwrap_or_else(|| "NONE".into());
    LaneInfo {
        name: name.to_owned(),
        color: configured.filter(|_| has_filament).unwrap_or(EMPTY_COLOR),
        has_color: configured.is_some(),
        has_filament,
        loaded,
        material: text("material"),
        weight: number(&lane["weight"]),
        map: text("map"),
        runout,
    }
}

/// Readable text and button tint for a lane color (Tauri: luminance below 0.6 is dark).
fn contrast(color: u32) -> (slint::Color, slint::Color) {
    let channel = |shift: u32| f64::from((color >> shift) & 0xff);
    let luminance = (0.2126 * channel(16) + 0.7152 * channel(8) + 0.0722 * channel(0)) / 255.;
    if luminance < 0.6 {
        (rgb(0xffffff), slint::Color::from_argb_u8(41, 255, 255, 255))
    } else {
        (rgb(0x000000), slint::Color::from_argb_u8(31, 0, 0, 0))
    }
}

fn hex(color: slint::Color) -> String {
    format!(
        "{:02X}{:02X}{:02X}",
        color.red(),
        color.green(),
        color.blue()
    )
}

impl State {
    fn printing(&self) -> bool {
        self.object("print_stats")["state"].as_str() == Some("printing")
    }

    fn lane(&self, name: &str) -> Option<LaneInfo> {
        units(&self.status)
            .into_iter()
            .flat_map(|(_, lanes)| lanes)
            .find(|lane| lane.name == name)
    }

    fn lane_model(&self, ui: &Moondash, lane: &LaneInfo) -> Lane {
        let (ink, overlay) = contrast(lane.color);
        Lane {
            name: lane.name.as_str().into(),
            material: if lane.material.is_empty() {
                tr(ui, "afc_empty").into()
            } else {
                lane.material.as_str().into()
            },
            weight: lane
                .weight
                .map(|weight| format!("{weight:.0} g").into())
                .unwrap_or_default(),
            fill: lane
                .weight
                .map_or(-1., |weight| (weight / 1000.).clamp(0., 1.) as f32),
            color: rgb(lane.color),
            ink,
            overlay,
            loaded: lane.loaded,
            has_filament: lane.has_filament,
            has_runout: !lane.runout.eq_ignore_ascii_case("none"),
            map: lane.map.as_str().into(),
            busy: self
                .afc_busy
                .get(&lane.name)
                .copied()
                .unwrap_or_default()
                .into(),
        }
    }

    /// Push units and lanes to the UI; models only change when the data does.
    pub(super) fn update_afc(&mut self, ui: &Moondash) {
        let units = units(&self.status);
        let shown: Vec<(String, Vec<Lane>)> = units
            .iter()
            .map(|(name, lanes)| {
                let lanes = lanes.iter().map(|lane| self.lane_model(ui, lane)).collect();
                (name.clone(), lanes)
            })
            .collect();
        let index = shown
            .iter()
            .position(|(name, _)| *name == self.afc_unit)
            .unwrap_or_default();
        if let Some((name, _)) = shown.get(index) {
            self.afc_unit = name.clone();
        }
        if shown != self.afc_shown {
            let models: Vec<AfcUnit> = shown
                .iter()
                .map(|(name, lanes)| AfcUnit {
                    name: name.as_str().into(),
                    lanes: ModelRc::new(VecModel::from(lanes.clone())),
                })
                .collect();
            ui.set_afc_units(ModelRc::new(VecModel::from(models)));
            self.afc_shown = shown;
        }
        let lanes = self
            .afc_shown
            .get(index)
            .map(|(_, lanes)| lanes.clone())
            .unwrap_or_default();
        set_model(&ui.get_afc_lanes(), &lanes, |model| ui.set_afc_lanes(model));
        ui.set_afc_unit_index(index as i32);
        self.open_dialog_for_new_filament(ui, &units);
    }

    /// Like the Tauri app: when filament is inserted into a lane that has no color
    /// yet but already knows its material and weight (e.g. from Spoolman), open the
    /// lane dialog so the color can be set.
    fn open_dialog_for_new_filament(&mut self, ui: &Moondash, units: &[(String, Vec<LaneInfo>)]) {
        let active = matches!(
            self.object("print_stats")["state"].as_str(),
            Some("printing" | "paused")
        );
        let lanes = units.iter().flat_map(|(_, lanes)| lanes);
        let current: HashMap<String, bool> = lanes
            .clone()
            .map(|lane| (lane.name.clone(), lane.has_filament))
            .collect();
        if let Some(previous) = &self.afc_filament {
            for lane in lanes.clone() {
                if previous.get(&lane.name) == Some(&false) && lane.has_filament && !active {
                    self.afc_pending.insert(lane.name.clone());
                }
                if !lane.has_filament {
                    self.afc_pending.remove(&lane.name);
                }
            }
        }
        self.afc_filament = Some(current);
        self.close_dialog_once_colored(ui, units);
        if active || !ui.get_afc_dialog().is_empty() {
            return;
        }
        let ready = lanes
            .filter(|lane| self.afc_pending.contains(&lane.name))
            .find(|lane| {
                lane.has_filament
                    && !lane.has_color
                    && !lane.material.is_empty()
                    && lane.weight.is_some()
            })
            .cloned();
        if let Some(lane) = ready {
            self.afc_pending.remove(&lane.name);
            log::info!(target: "moondash::ui", "Opened the lane dialog for new filament in {}", lane.name);
            self.open_lane_dialog(ui, &lane);
            self.afc_auto_lane = Some(lane.name.clone());
        }
    }

    /// Closes the lane dialog that opened for new filament once something else, such
    /// as the web interface, has given the lane a color.
    fn close_dialog_once_colored(&mut self, ui: &Moondash, units: &[(String, Vec<LaneInfo>)]) {
        let Some(name) = &self.afc_auto_lane else {
            return;
        };
        if ui.get_afc_dialog() != "lane" || self.afc_dialog_lane != *name {
            self.afc_auto_lane = None;
            return;
        }
        let colored = units
            .iter()
            .flat_map(|(_, lanes)| lanes)
            .any(|lane| lane.name == *name && lane.has_color);
        if !colored || ui.get_afc_dialog_busy() {
            return;
        }
        log::info!(target: "moondash::ui", "Closed the lane dialog of {name}: it got a color elsewhere");
        self.afc_auto_lane = None;
        fade_dialog_out(ui);
        ui.set_afc_dialog("".into());
        // The color picker of that dialog as well.
        if ui.get_dialog_mode() == "color" && self.dialog.action == "afc-color" {
            ui.set_dialog_mode("".into());
        }
    }

    fn open_lane_dialog(&mut self, ui: &Moondash, lane: &LaneInfo) {
        self.afc_auto_lane = None;
        self.afc_dialog_lane = lane.name.clone();
        ui.set_afc_dialog_lane(self.lane_model(ui, lane));
        ui.set_afc_edit_material(lane.material.as_str().into());
        // Tauri's material choices, plus the lane's own material if it isn't one.
        let mut materials: Vec<slint::SharedString> = MATERIALS
            .iter()
            .map(|material| (*material).into())
            .collect();
        if !lane.material.is_empty()
            && !MATERIALS
                .iter()
                .any(|material| material.eq_ignore_ascii_case(&lane.material))
        {
            materials.insert(0, lane.material.as_str().into());
        }
        ui.set_afc_edit_materials(ModelRc::new(VecModel::from(materials)));
        self.set_edit_color(
            ui,
            if lane.has_color {
                lane.color
            } else {
                EMPTY_COLOR
            },
        );
        ui.set_afc_edit_weight(lane.weight.map_or(-1, |weight| weight.round() as i32));
        ui.set_afc_dialog_busy(false);
        ui.set_afc_dialog_error("".into());
        ui.set_afc_dialog("lane".into());
    }

    /// Snapshot of the window for a unit switch wipe (skipped without animations).
    fn snapshot_for_wipe(&self, ui: &Moondash) {
        if ui.global::<Motion>().get_enabled()
            && let Ok(pixels) = ui.window().take_snapshot()
        {
            ui.set_transition_snapshot(slint::Image::from_rgba8(pixels));
        }
    }

    fn set_edit_color(&self, ui: &Moondash, color: u32) {
        ui.set_afc_edit_color(rgb(color));
        ui.set_afc_edit_color_hex(format!("#{color:06X}").into());
        ui.set_afc_edit_ink(contrast(color).0);
    }

    /// Colors of the other lanes with filament in the same unit as `lane`.
    fn unit_colors(&self, lane: &str) -> Vec<u32> {
        let mut colors: Vec<u32> = units(&self.status)
            .into_iter()
            .find(|(_, lanes)| lanes.iter().any(|candidate| candidate.name == lane))
            .map(|(_, lanes)| {
                lanes
                    .into_iter()
                    .filter(|candidate| candidate.name != lane && candidate.color != EMPTY_COLOR)
                    .map(|candidate| candidate.color)
                    .collect()
            })
            .unwrap_or_default();
        colors.dedup();
        colors
    }

    fn run_lane_command(&mut self, ui: &Moondash, lane: &str, kind: &'static str, script: String) {
        self.afc_busy.insert(lane.to_owned(), kind);
        self.call(
            ui,
            "printer.gcode.script",
            json!({ "script": script }),
            format!("afc-busy:{lane}"),
        );
        self.update_afc(ui);
    }

    /// AFC actions from the UI; returns false for actions it doesn't handle.
    pub(super) fn afc_action(&mut self, ui: &Moondash, action: &str, argument: &str) -> bool {
        match action {
            "afc-unit" => {
                let order: Vec<String> = units(&self.status)
                    .into_iter()
                    .map(|(name, _)| name)
                    .collect();
                let from = order.iter().position(|name| *name == self.afc_unit);
                let to = order.iter().position(|name| name == argument);
                if let (Some(from), Some(to)) = (from, to)
                    && from != to
                {
                    // Slide like the page wipe: a unit further down comes in from below.
                    self.snapshot_for_wipe(ui);
                    ui.set_afc_unit_direction(if to > from { 1 } else { -1 });
                }
                self.afc_unit = argument.into();
                self.update_afc(ui);
            }
            "afc-open-unit" => {
                self.afc_unit = argument.into();
                self.navigate(ui, "tune", "afc");
            }
            "afc-load" | "afc-unload" => {
                let Some(lane) = self.lane(argument) else {
                    return true;
                };
                if self.printing() || lane.loaded || self.afc_busy.contains_key(argument) {
                    return true;
                }
                let lane_arg = gcode_arg(argument);
                if action == "afc-load" {
                    self.run_lane_command(
                        ui,
                        argument,
                        "load",
                        format!("TOOL_LOAD LANE={lane_arg}"),
                    );
                } else {
                    self.run_lane_command(
                        ui,
                        argument,
                        "eject",
                        format!("LANE_UNLOAD LANE={lane_arg}"),
                    );
                }
            }
            // Unload the lane that's loaded into the toolhead (back to its hub).
            "afc-tool-unload" => {
                let Some(lane) = self.lane(argument) else {
                    return true;
                };
                if self.printing() || !lane.loaded || self.afc_busy.contains_key(argument) {
                    return true;
                }
                let lane_arg = gcode_arg(argument);
                self.run_lane_command(
                    ui,
                    argument,
                    "unload",
                    format!("TOOL_UNLOAD LANE={lane_arg}"),
                );
            }
            "afc-edit" => {
                if let Some(lane) = self.lane(argument)
                    && !self.printing()
                    && !lane.loaded
                    && !self.afc_busy.contains_key(argument)
                {
                    self.open_lane_dialog(ui, &lane);
                }
            }
            "afc-edit-color" => {
                let lane = self.afc_dialog_lane.clone();
                let selected = {
                    let color = ui.get_afc_edit_color();
                    (u32::from(color.red()) << 16)
                        | (u32::from(color.green()) << 8)
                        | u32::from(color.blue())
                };
                // Colors of the other lanes in the same unit, as in the Tauri dialog.
                let extras = self.unit_colors(&lane);
                let title = tr(ui, "afc_choose_color");
                self.show_color_picker(ui, title, "afc-color", &lane, selected, extras);
            }
            "afc-edit-save" => {
                let lane = self.afc_dialog_lane.clone();
                let material = ui.get_afc_edit_material().trim().to_owned();
                let weight = ui.get_afc_edit_weight();
                let lane_arg = gcode_arg(&lane);
                let mut script = Vec::new();
                if !material.is_empty() {
                    script.push(format!(
                        "SET_MATERIAL LANE={lane_arg} MATERIAL={}",
                        gcode_arg(&material)
                    ));
                }
                script.push(format!(
                    "SET_COLOR LANE={lane_arg} COLOR={}",
                    hex(ui.get_afc_edit_color())
                ));
                if weight >= 0 {
                    script.push(format!("SET_WEIGHT LANE={lane_arg} WEIGHT={weight}"));
                }
                ui.set_afc_dialog_busy(true);
                ui.set_afc_dialog_error("".into());
                self.call(
                    ui,
                    "printer.gcode.script",
                    json!({ "script": script.join("\n") }),
                    "afc-edit-save",
                );
            }
            "afc-runout" => {
                let Some(lane) = self.lane(argument) else {
                    return true;
                };
                if self.printing() || self.afc_busy.contains_key(argument) {
                    return true;
                }
                let units = units(&self.status);
                let unit = units
                    .iter()
                    .position(|(_, lanes)| {
                        lanes.iter().any(|candidate| candidate.name == lane.runout)
                    })
                    .unwrap_or_default();
                self.afc_dialog_lane = lane.name.clone();
                ui.set_afc_dialog_lane(self.lane_model(ui, &lane));
                ui.set_afc_spool_unit(unit as i32);
                ui.set_afc_spool_destination(if lane.runout.eq_ignore_ascii_case("none") {
                    "NONE".into()
                } else {
                    lane.runout.as_str().into()
                });
                ui.set_afc_dialog_busy(false);
                ui.set_afc_dialog_error("".into());
                ui.set_afc_dialog("spool".into());
            }
            "afc-spool-unit" => {
                let Ok(to) = argument.parse::<i32>() else {
                    return true;
                };
                let from = ui.get_afc_spool_unit();
                if to != from {
                    // Slide like the Filament tab: a unit further down comes in from below.
                    self.snapshot_for_wipe(ui);
                    ui.set_afc_spool_direction(if to > from { 1 } else { -1 });
                    ui.set_afc_spool_unit(to);
                }
            }
            "afc-switch-unit" => {
                let Ok(to) = argument.parse::<i32>() else {
                    return true;
                };
                let from = ui.get_afc_switch_unit();
                if to != from {
                    self.snapshot_for_wipe(ui);
                    ui.set_afc_switch_direction(if to > from { 1 } else { -1 });
                    ui.set_afc_switch_unit(to);
                }
            }
            "afc-runout-save" => {
                let lane = self.afc_dialog_lane.clone();
                // Only lanes with filament other than the source can take over.
                let valid = argument == "NONE"
                    || units(&self.status)
                        .iter()
                        .flat_map(|(_, lanes)| lanes)
                        .any(|candidate| {
                            candidate.name == argument
                                && candidate.name != lane
                                && candidate.has_filament
                        });
                if !valid {
                    return true;
                }
                ui.set_afc_dialog_busy(true);
                ui.set_afc_dialog_error("".into());
                self.call(
                    ui,
                    "printer.gcode.script",
                    json!({ "script": format!("SET_RUNOUT LANE={} RUNOUT={}", gcode_arg(&lane), gcode_arg(argument)) }),
                    "afc-runout-save",
                );
            }
            "afc-dialog-close" => {
                if !ui.get_afc_dialog_busy() {
                    fade_dialog_out(ui);
                    ui.set_afc_dialog("".into());
                }
            }
            _ => return false,
        }
        true
    }

    /// Color picked in the color picker for the lane dialog.
    pub(super) fn afc_color_picked(&mut self, ui: &Moondash, color: u32) {
        if ui.get_afc_dialog() == "lane" {
            self.set_edit_color(ui, color);
        }
        fade_dialog_out(ui);
        ui.set_dialog_mode("".into());
    }

    /// Lane switch for a tool in the print dialog: select the unit of the lane the
    /// tool currently uses.
    pub(super) fn open_lane_switch(&mut self, ui: &Moondash, tool: &str) {
        let units = units(&self.status);
        if units.is_empty() {
            return;
        }
        let mapped = units
            .iter()
            .flat_map(|(_, lanes)| lanes)
            .find(|lane| lane.map.eq_ignore_ascii_case(tool))
            .map(|lane| lane.name.clone())
            .unwrap_or_default();
        let unit = units
            .iter()
            .position(|(_, lanes)| lanes.iter().any(|lane| lane.name == mapped))
            .unwrap_or_default();
        self.print_mapping = Some(tool.into());
        ui.set_afc_switch_lane(mapped.into());
        ui.set_afc_switch_unit(unit as i32);
        ui.set_print_lane_picker(true);
    }

    /// Replies to AFC commands; returns false for other tags.
    pub(super) fn afc_reply(
        &mut self,
        ui: &Moondash,
        tag: &str,
        reply: &Result<Value, String>,
    ) -> bool {
        if let Some(lane) = tag.strip_prefix("afc-busy:") {
            self.afc_busy.remove(lane);
            if let Err(error) = reply {
                ui.set_message(error.as_str().into());
            }
            self.update_afc(ui);
            return true;
        }
        if !matches!(tag, "afc-edit-save" | "afc-runout-save") {
            return false;
        }
        ui.set_afc_dialog_busy(false);
        match reply {
            Ok(_) => {
                fade_dialog_out(ui);
                ui.set_afc_dialog("".into());
            }
            Err(error) if tag == "afc-runout-save" => {
                log::warn!(target: "moondash::ui", "Infinite Spool update failed: {error}");
                ui.set_afc_dialog_error(tr(ui, "afc_spool_error").into());
            }
            Err(error) => ui.set_afc_dialog_error(error.as_str().into()),
        }
        true
    }
}

/// Fake AFC with two Box Turtle units for trying the AFC UI without the hardware.
/// Lane commands change the simulated lanes instead of going to the printer.
pub(super) struct AfcSimulation {
    lanes: Vec<SimLane>,
    /// The status needs to be re-applied after a change.
    pub changed: bool,
}

struct SimLane {
    name: String,
    unit: &'static str,
    color: String,
    material: String,
    weight: f64,
    prep: bool,
    tool_loaded: bool,
    map: String,
    runout: String,
}

impl AfcSimulation {
    const UNITS: [(&'static str, &'static str); 2] = [
        ("Box_Turtle Turtle_1", "Turtle_1"),
        ("Box_Turtle Turtle_2", "Turtle_2"),
    ];

    pub(super) fn new() -> Self {
        let lane = |index: usize, color: &str, material: &str, weight: f64, map: &str| SimLane {
            name: format!("lane{index}"),
            unit: if index <= 4 { "Turtle_1" } else { "Turtle_2" },
            color: color.into(),
            material: material.into(),
            weight,
            prep: !material.is_empty(),
            tool_loaded: index == 1,
            map: map.into(),
            runout: "NONE".into(),
        };
        Self {
            lanes: vec![
                lane(1, "#D32F2F", "PLA", 860., "T0"),
                lane(2, "#1E88E5", "PETG", 412., "T1"),
                lane(3, "", "", 0., "T2"),
                lane(4, "#F5F5F5", "ABS", 1000., "T3"),
                lane(5, "#212121", "ASA", 655., "T4"),
                lane(6, "#FDD835", "TPU", 230., "T5"),
                lane(7, "", "", 0., "T6"),
                lane(8, "#43A047", "PLA", 990., "T7"),
            ],
            changed: false,
        }
    }

    /// Insert a spool without a color into the first empty lane, as a Spoolman
    /// setup would, to try the automatic lane dialog.
    pub(super) fn insert_filament(&mut self) {
        if let Some(lane) = self.lanes.iter_mut().find(|lane| !lane.prep) {
            lane.prep = true;
            lane.color.clear();
            lane.material = "PLA".into();
            lane.weight = 1000.;
            self.changed = true;
        }
    }

    pub(super) fn patch(&self, status: &mut Map<String, Value>) {
        let loaded = self
            .lanes
            .iter()
            .find(|lane| lane.tool_loaded)
            .map(|lane| lane.name.clone());
        status.insert(
            "AFC".into(),
            json!({
                "units": Self::UNITS.map(|(id, _)| id),
                "lanes": self.lanes.iter().map(|lane| &lane.name).collect::<Vec<_>>(),
                "current_load": loaded,
                "message": {"message": "", "type": ""},
            }),
        );
        for (_, unit) in Self::UNITS {
            let lanes: Vec<_> = self
                .lanes
                .iter()
                .filter(|lane| lane.unit == unit)
                .map(|lane| &lane.name)
                .collect();
            status.insert(format!("AFC_BoxTurtle {unit}"), json!({ "lanes": lanes }));
        }
        for lane in &self.lanes {
            status.insert(
                format!("AFC_stepper {}", lane.name),
                json!({
                    "unit": lane.unit,
                    "color": lane.color,
                    "material": lane.material,
                    "weight": lane.weight,
                    "prep": lane.prep,
                    "load": lane.prep,
                    "loaded_to_hub": false,
                    "tool_loaded": lane.tool_loaded,
                    "status": if lane.tool_loaded { "Tooled" } else if lane.prep { "Loaded" } else { "None" },
                    "map": lane.map,
                    "runout_lane": lane.runout,
                }),
            );
        }
    }

    /// Apply AFC commands from a G-code script. Returns how long the command takes,
    /// or None when the script isn't for the AFC.
    pub(super) fn handle(&mut self, script: &str) -> Option<Duration> {
        let mut delay = None;
        for line in script.lines() {
            let mut words = line.split_whitespace();
            let command = words.next()?.to_ascii_uppercase();
            let args: HashMap<String, String> = words
                .filter_map(|word| word.split_once('='))
                .map(|(key, value)| (key.to_ascii_uppercase(), value.trim_matches('"').to_owned()))
                .collect();
            let lane_name = args.get("LANE").cloned().unwrap_or_default();
            let index = self.lanes.iter().position(|lane| lane.name == lane_name);
            match (command.as_str(), index) {
                ("SET_COLOR", Some(index)) => {
                    self.lanes[index].color = format!("#{}", args.get("COLOR")?)
                }
                ("SET_MATERIAL", Some(index)) => {
                    self.lanes[index].material = args.get("MATERIAL")?.clone()
                }
                ("SET_WEIGHT", Some(index)) => {
                    self.lanes[index].weight = args.get("WEIGHT")?.parse().ok()?
                }
                ("SET_RUNOUT", Some(index)) => {
                    self.lanes[index].runout = args.get("RUNOUT")?.clone()
                }
                ("SET_MAP", Some(index)) => {
                    let map = args.get("MAP")?.clone();
                    let previous = std::mem::replace(&mut self.lanes[index].map, map.clone());
                    for (other, lane) in self.lanes.iter_mut().enumerate() {
                        if other != index && lane.map == map {
                            lane.map = previous.clone();
                        }
                    }
                }
                ("TOOL_LOAD", Some(index)) => {
                    for lane in &mut self.lanes {
                        lane.tool_loaded = false;
                    }
                    self.lanes[index].tool_loaded = true;
                    delay = Some(Duration::from_secs(2));
                }
                ("TOOL_UNLOAD", Some(index)) => {
                    self.lanes[index].tool_loaded = false;
                    delay = Some(Duration::from_secs(2));
                }
                ("LANE_UNLOAD", Some(index)) => {
                    let lane = &mut self.lanes[index];
                    lane.prep = false;
                    lane.tool_loaded = false;
                    lane.material.clear();
                    lane.color.clear();
                    lane.weight = 0.;
                    delay = Some(Duration::from_secs(2));
                }
                _ => return None,
            }
        }
        self.changed = true;
        Some(delay.unwrap_or(Duration::from_millis(150)))
    }
}

/// A reply the AFC simulation delivers once its command "finishes".
pub(super) struct SimReply {
    pub due: Instant,
    pub tag: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn status(value: Value) -> Map<String, Value> {
        value.as_object().cloned().unwrap()
    }

    #[test]
    fn units_map_afc_ids_to_objects_and_keep_lane_order() {
        let status = status(json!({
            "AFC": {"units": ["Box_Turtle Turtle_1"], "current_load": "lane2"},
            "AFC_BoxTurtle Turtle_1": {"lanes": ["lane2", "lane1"]},
            "AFC_stepper lane1": {"prep": true, "color": "#ff0000", "material": "PLA", "weight": 500.4, "runout_lane": "lane2"},
            "AFC_stepper lane2": {"prep": true, "color": "", "material": " ", "map": "T0"},
        }));
        let units = units(&status);
        assert_eq!(units.len(), 1);
        let (name, lanes) = &units[0];
        assert_eq!(name, "Turtle_1");
        assert_eq!(
            lanes
                .iter()
                .map(|lane| lane.name.as_str())
                .collect::<Vec<_>>(),
            ["lane2", "lane1"]
        );
        let (lane2, lane1) = (&lanes[0], &lanes[1]);
        assert!(lane2.loaded && lane2.has_filament && !lane2.has_color);
        assert_eq!(
            (lane2.color, lane2.material.as_str(), lane2.map.as_str()),
            (EMPTY_COLOR, "", "T0")
        );
        assert_eq!(lane2.runout, "NONE");
        assert!(!lane1.loaded && lane1.has_color);
        assert_eq!((lane1.color, lane1.runout.as_str()), (0xff0000, "lane2"));
    }

    #[test]
    fn lanes_without_unit_objects_form_one_unit_and_empty_lanes_are_grey() {
        let status = status(json!({
            "AFC": {"units": []},
            "AFC_stepper lane1": {"prep": false, "color": "#00ff00"},
        }));
        let units = units(&status);
        assert_eq!(units[0].0, "AFC");
        assert_eq!(units[0].1[0].color, EMPTY_COLOR);
        assert!(units[0].1[0].has_color && !units[0].1[0].has_filament);
    }

    #[test]
    fn simulation_applies_lane_commands() {
        let mut simulation = AfcSimulation::new();
        assert!(
            simulation
                .handle("SET_COLOR LANE=lane2 COLOR=00FF00\nSET_WEIGHT LANE=lane2 WEIGHT=100")
                .is_some()
        );
        assert!(simulation.handle("G28").is_none());
        let mut status = Map::new();
        simulation.patch(&mut status);
        assert_eq!(status["AFC_stepper lane2"]["color"], "#00FF00");
        assert_eq!(status["AFC_stepper lane2"]["weight"], 100.0);
    }
}
