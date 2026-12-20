//! Layout of the skip-object dialog: Klipper's `exclude_object` polygons projected onto
//! a square 1000×1000 preview canvas (bed Y axis pointing up).

use crate::{SkipObject, print_files::array};
use serde_json::Value;

const CANVAS: f64 = 1000.;
const MARKER: f64 = 36.;

pub const SELECTABLE: i32 = 0;
pub const CURRENT: i32 = 1;
pub const EXCLUDED: i32 = 2;

type Point = (f64, f64);

fn point(value: &Value) -> Option<Point> {
    let (x, y) = match value {
        Value::Array(pair) => (pair.first()?.as_f64()?, pair.get(1)?.as_f64()?),
        Value::Object(map) => (map.get("x")?.as_f64()?, map.get("y")?.as_f64()?),
        _ => return None,
    };
    (x.is_finite() && y.is_finite()).then_some((x, y))
}

fn config_number(config: &Value, section: &str, key: &str) -> Option<f64> {
    let value = &config[section][key];
    value
        .as_f64()
        .or_else(|| value.as_str()?.trim().parse().ok())
        .filter(|value| value.is_finite())
}

struct Parsed {
    name: String,
    state: i32,
    polygon: Vec<Point>,
    marker: Option<Point>,
}

pub fn layout(exclude_object: &Value, configfile: &Value) -> Vec<SkipObject> {
    let excluded: Vec<&str> = array(&exclude_object["excluded_objects"])
        .iter()
        .filter_map(Value::as_str)
        .collect();
    let current = exclude_object["current_object"].as_str().unwrap_or("");
    let state_of = |name: &str| {
        if excluded.contains(&name) {
            EXCLUDED
        } else if name == current {
            CURRENT
        } else {
            SELECTABLE
        }
    };

    let mut parsed: Vec<Parsed> = array(&exclude_object["objects"])
        .iter()
        .filter_map(|object| {
            let name = object["name"].as_str()?.trim();
            if name.is_empty() {
                return None;
            }
            let polygon: Vec<Point> = array(&object["polygon"]).iter().filter_map(point).collect();
            let marker = point(&object["center"])
                .or_else(|| point(&object["location"]))
                .or_else(|| {
                    (!polygon.is_empty()).then(|| {
                        let count = polygon.len() as f64;
                        (
                            polygon.iter().map(|p| p.0).sum::<f64>() / count,
                            polygon.iter().map(|p| p.1).sum::<f64>() / count,
                        )
                    })
                })
                .or_else(|| (name == current).then_some((0., 0.)));
            Some(Parsed {
                name: name.to_owned(),
                state: state_of(name),
                polygon,
                marker,
            })
        })
        .collect();
    if !current.is_empty() && parsed.iter().all(|object| object.name != current) {
        parsed.insert(
            0,
            Parsed {
                name: current.to_owned(),
                state: state_of(current),
                polygon: Vec::new(),
                marker: Some((0., 0.)),
            },
        );
    }

    // Bed bounds from the configured axis range, else the extent of the objects.
    let config = &configfile["config"];
    let (mut min_x, mut max_x, mut min_y, mut max_y) = (0f64, 100f64, 0f64, 100f64);
    let points: Vec<Point> = parsed
        .iter()
        .flat_map(|object| object.polygon.iter().chain(&object.marker).copied())
        .collect();
    if !points.is_empty() {
        let fold = |select: fn(&Point) -> f64| {
            points
                .iter()
                .map(select)
                .fold((0f64, 100f64), |(low, high), v| (low.min(v), high.max(v)))
        };
        (min_x, max_x) = fold(|p| p.0);
        (min_y, max_y) = fold(|p| p.1);
    }
    let min_x = config_number(config, "stepper_x", "position_min").unwrap_or(min_x);
    let max_x = config_number(config, "stepper_x", "position_max").unwrap_or(max_x);
    let min_y = config_number(config, "stepper_y", "position_min").unwrap_or(min_y);
    let max_y = config_number(config, "stepper_y", "position_max").unwrap_or(max_y);
    let (width, height) = ((max_x - min_x).max(1.), (max_y - min_y).max(1.));
    let padding = width.max(height) * 0.04;
    let side = width.max(height) + 2. * padding;
    let scale = CANVAS / side;
    // Centre the bed on the square canvas.
    let offset_x = (side - width) / 2.;
    let offset_y = (side - height) / 2.;
    let project = |(x, y): Point| {
        (
            (x - min_x + offset_x) * scale,
            (max_y - y + offset_y) * scale,
        )
    };

    parsed
        .into_iter()
        .map(|object| {
            let has_polygon = object.polygon.len() >= 3;
            let points: Vec<Point> = if has_polygon {
                object.polygon.iter().copied().map(project).collect()
            } else {
                Vec::new()
            };
            let (mut x0, mut y0, mut x1, mut y1) = (f64::MAX, f64::MAX, f64::MIN, f64::MIN);
            let mut commands = String::new();
            for (index, (x, y)) in points.iter().enumerate() {
                commands += &format!("{} {x:.1} {y:.1} ", if index == 0 { 'M' } else { 'L' });
                x0 = x0.min(*x);
                y0 = y0.min(*y);
                x1 = x1.max(*x);
                y1 = y1.max(*y);
            }
            if has_polygon {
                commands.push('Z');
            } else if let Some(marker) = object.marker {
                let (x, y) = project(marker);
                (x0, y0, x1, y1) = (x - MARKER, y - MARKER, x + MARKER, y + MARKER);
            } else {
                (x0, y0, x1, y1) = (0., 0., 0., 0.);
            }
            SkipObject {
                name: object.name.into(),
                state: object.state,
                commands: commands.into(),
                has_polygon,
                has_marker: has_polygon || object.marker.is_some(),
                x: x0 as f32,
                y: y0 as f32,
                width: (x1 - x0) as f32,
                height: (y1 - y0) as f32,
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn projects_polygons_with_flipped_y_and_flags_states() {
        let objects = layout(
            &json!({
                "objects": [
                    {"name": "a", "polygon": [[0, 0], [10, 0], [10, 10], [0, 10]]},
                    {"name": "b", "center": [50, 50]},
                ],
                "excluded_objects": ["b"],
                "current_object": "a",
            }),
            &json!({"config": {
                "stepper_x": {"position_min": "0", "position_max": "100"},
                "stepper_y": {"position_min": "0", "position_max": "100"},
            }}),
        );
        assert_eq!(objects.len(), 2);
        assert_eq!((objects[0].state, objects[1].state), (CURRENT, EXCLUDED));
        assert!(objects[0].has_polygon && !objects[1].has_polygon);
        // Bottom-left of the bed is the bottom-left of the canvas (large y).
        assert!(objects[0].y + objects[0].height > 800.);
        assert!(objects[0].x < 100.);
        assert!(objects[0].commands.starts_with("M "));
    }

    #[test]
    fn unprintable_objects_are_dropped_and_current_is_added() {
        let objects = layout(
            &json!({"objects": [{"name": " "}], "current_object": "ghost"}),
            &Value::Null,
        );
        assert_eq!(objects.len(), 1);
        assert_eq!(objects[0].name, "ghost");
        assert!(objects[0].has_marker);
    }
}
