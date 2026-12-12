// Copyright (c) 2026 Fouzi Djaafri
//
// See the NOTICE file(s) distributed with this work for additional
// information regarding copyright ownership.
//
// This program and the accompanying materials are made available under the
// terms of the Apache License 2.0 which is available at
// https://www.apache.org/licenses/LICENSE-2.0
//
// SPDX-License-Identifier: Apache-2.0

//! The mapping table: which VSS signal backs which AAOS property, and how its unit converts.

use std::collections::HashMap;
use std::path::Path;

use serde::Deserialize;

use crate::pb::kuksa::value::TypedValue;
use crate::pb::vhal;

/// One file of [`Property`] rows.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Mapping {
    pub properties: Vec<Property>,
}

/// How an AAOS property carries its value.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ValueType {
    Float,
    Int32,
    Int64,
}

/// Access advertised through the AAOS property and area configurations.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Access {
    #[default]
    Read,
    ReadWrite,
}

/// How an AAOS property changes, as `VehiclePropertyChangeMode`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChangeMode {
    Static,
    OnChange,
    Continuous,
}

/// One AAOS property and area, backed by one VSS signal.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Property {
    /// The AAOS name, for logs and `Dump`.
    pub name: String,
    /// The AAOS property ID, as in `VehicleProperty.aidl`.
    pub prop: i32,
    /// The area ID; 0 for a global property.
    #[serde(default)]
    pub area: i32,
    /// The VSS path in the databroker.
    pub vss: String,
    #[serde(rename = "type")]
    pub value_type: ValueType,
    #[serde(default)]
    pub access: Access,
    /// Override the scalar type sent to Databroker when it differs from the AAOS type.
    #[serde(default)]
    pub write_type: Option<ValueType>,
    /// AAOS value = VSS value * scale + offset.
    #[serde(default = "one")]
    pub scale: f64,
    #[serde(default)]
    pub offset: f64,
    pub change_mode: ChangeMode,
    #[serde(default)]
    pub min_sample_rate: f32,
    #[serde(default)]
    pub max_sample_rate: f32,
    /// For an enum property: VSS value -> AAOS value. A VSS value not listed does not convert.
    /// When set, `scale` and `offset` are not used.
    #[serde(default)]
    pub values: std::collections::BTreeMap<i64, i64>,
    /// The property's `configArray`, such as the supported gears of `GEAR_SELECTION`.
    #[serde(default)]
    pub config_array: Vec<i32>,
    /// Optional floating-point range and step in AAOS units.
    #[serde(default)]
    pub min_float: Option<f32>,
    #[serde(default)]
    pub max_float: Option<f32>,
    #[serde(default)]
    pub float_step: Option<f32>,
}

fn one() -> f64 {
    1.0
}

/// Why a mapping file was refused.
#[derive(Debug, thiserror::Error)]
pub enum MappingError {
    #[error("cannot read mapping {path}: {source}")]
    Read {
        path: String,
        source: std::io::Error,
    },
    #[error("mapping {path} is not valid: {source}")]
    Parse {
        path: String,
        source: serde_yaml_ng::Error,
    },
    #[error("mapping has two rows for property {prop:#x} area {area}")]
    Duplicate { prop: i32, area: i32 },
    #[error(
        "mapping row {name}: rows for property {prop:#x} must share type, change_mode, sample rates and config_array"
    )]
    AreaMismatch { name: String, prop: i32 },
    #[error(
        "mapping row {name}: a continuous property needs 0 < min_sample_rate <= max_sample_rate"
    )]
    SampleRate { name: String },
    #[error("mapping row {name}: invalid float range or step")]
    FloatRange { name: String },
    #[error("mapping row {name}: writable conversion must be finite and reversible")]
    WriteConversion { name: String },
}

impl Mapping {
    pub fn load(path: &Path) -> Result<Self, MappingError> {
        let text = std::fs::read_to_string(path).map_err(|source| MappingError::Read {
            path: path.display().to_string(),
            source,
        })?;
        Self::parse(&text).map_err(|e| match e {
            MappingError::Parse { source, .. } => MappingError::Parse {
                path: path.display().to_string(),
                source,
            },
            other => other,
        })
    }

    pub fn parse(text: &str) -> Result<Self, MappingError> {
        let m: Mapping = serde_yaml_ng::from_str(text).map_err(|source| MappingError::Parse {
            path: "<text>".into(),
            source,
        })?;
        let mut seen = std::collections::HashSet::new();
        let mut first_rows: HashMap<i32, &Property> = HashMap::new();
        for p in &m.properties {
            if !seen.insert((p.prop, p.area)) {
                return Err(MappingError::Duplicate {
                    prop: p.prop,
                    area: p.area,
                });
            }
            let first = *first_rows.entry(p.prop).or_insert(p);
            if !p.same_property_config(first) {
                return Err(MappingError::AreaMismatch {
                    name: p.name.clone(),
                    prop: p.prop,
                });
            }
            match (p.min_float, p.max_float, p.float_step) {
                (None, None, None) => {}
                (Some(min), Some(max), Some(step))
                    if p.value_type == ValueType::Float
                        && min.is_finite()
                        && max.is_finite()
                        && step.is_finite()
                        && min < max
                        && step > 0.0
                        && (((max - min) / step).round() - (max - min) / step).abs() < 1e-4 => {}
                _ => {
                    return Err(MappingError::FloatRange {
                        name: p.name.clone(),
                    });
                }
            }
            if p.access == Access::ReadWrite {
                let reversible = if p.values.is_empty() {
                    p.scale.is_finite() && p.scale != 0.0 && p.offset.is_finite()
                } else {
                    let values: std::collections::HashSet<_> = p.values.values().collect();
                    values.len() == p.values.len()
                };
                if !reversible || p.change_mode == ChangeMode::Static {
                    return Err(MappingError::WriteConversion {
                        name: p.name.clone(),
                    });
                }
            }
            if p.change_mode == ChangeMode::Continuous
                && !(p.min_sample_rate > 0.0 && p.min_sample_rate <= p.max_sample_rate)
            {
                return Err(MappingError::SampleRate {
                    name: p.name.clone(),
                });
            }
        }
        Ok(m)
    }

    /// Rows by `(prop, area)`.
    pub fn index(&self) -> HashMap<(i32, i32), Property> {
        self.properties
            .iter()
            .map(|p| ((p.prop, p.area), p.clone()))
            .collect()
    }
}

/// The configurations AAOS reads at boot: one per property, with every mapped area, in
/// property and area order.
pub fn prop_configs<'a>(
    properties: impl IntoIterator<Item = &'a Property>,
) -> Vec<vhal::VehiclePropConfig> {
    let mut rows: Vec<_> = properties.into_iter().collect();
    rows.sort_by_key(|p| (p.prop, p.area));
    let mut configs: Vec<vhal::VehiclePropConfig> = Vec::new();
    for row in rows {
        let config = row.config();
        match configs.last_mut() {
            Some(last) if last.prop == config.prop => {
                // AOSP wants the access common to all areas here; each area keeps its own.
                if row.access == Access::Read {
                    last.access = config.access;
                }
                last.area_configs.extend(config.area_configs);
            }
            _ => configs.push(config),
        }
    }
    configs
}

impl Property {
    /// Whether the fields AAOS holds once per property, not per area, match `other`.
    fn same_property_config(&self, other: &Self) -> bool {
        self.value_type == other.value_type
            && self.change_mode == other.change_mode
            && self.min_sample_rate == other.min_sample_rate
            && self.max_sample_rate == other.max_sample_rate
            && self.config_array == other.config_array
    }

    /// The `VehiclePropConfig` for this row's area alone; see [`prop_configs`].
    pub fn config(&self) -> vhal::VehiclePropConfig {
        let change_mode = match self.change_mode {
            ChangeMode::Static => vhal::VehiclePropertyChangeMode::Static,
            ChangeMode::OnChange => vhal::VehiclePropertyChangeMode::OnChange,
            ChangeMode::Continuous => vhal::VehiclePropertyChangeMode::Continuous,
        };
        let access = match self.access {
            Access::Read => vhal::VehiclePropertyAccess::Read,
            Access::ReadWrite => vhal::VehiclePropertyAccess::ReadWrite,
        };
        vhal::VehiclePropConfig {
            prop: self.prop,
            access: access as i32,
            change_mode: change_mode as i32,
            area_configs: vec![vhal::VehicleAreaConfig {
                area_id: self.area,
                access: access as i32,
                min_float_value: self.min_float.unwrap_or_default(),
                max_float_value: self.max_float.unwrap_or_default(),
                ..Default::default()
            }],
            config_array: self.config_array.clone(),
            min_sample_rate: self.min_sample_rate,
            max_sample_rate: self.max_sample_rate,
            ..Default::default()
        }
    }

    /// Convert exactly one AAOS scalar to the value sent in an actuation request.
    pub fn to_actuation(&self, value: &vhal::VehiclePropValue) -> Option<TypedValue> {
        if !value.byte_values.is_empty() || !value.string_value.is_empty() {
            return None;
        }
        let number = match (
            self.value_type,
            value.float_values.as_slice(),
            value.int32_values.as_slice(),
            value.int64_values.as_slice(),
        ) {
            (ValueType::Float, [v], [], []) if v.is_finite() => WriteNumber::Float(f64::from(*v)),
            (ValueType::Int32, [], [v], []) => WriteNumber::Integer(i64::from(*v)),
            (ValueType::Int64, [], [], [v]) => WriteNumber::Integer(*v),
            _ => return None,
        };

        let number = match (number, self.min_float, self.max_float, self.float_step) {
            (WriteNumber::Float(value), Some(min), Some(max), Some(step)) => {
                let min = f64::from(min);
                let max = f64::from(max);
                let step = f64::from(step);
                if !(min..=max).contains(&value) {
                    return None;
                }
                WriteNumber::Float((min + ((value - min) / step).round() * step).clamp(min, max))
            }
            (value, _, _, _) => value,
        };

        let vss = if !self.values.is_empty() {
            let aaos = number.integer()?;
            let (vss, _) = self.values.iter().find(|(_, value)| **value == aaos)?;
            WriteNumber::Integer(*vss)
        } else if self.scale == 1.0 && self.offset == 0.0 {
            number
        } else {
            let converted = (number.exact_float()? - self.offset) / self.scale;
            WriteNumber::Float(converted)
        };

        match self.write_type.unwrap_or(self.value_type) {
            ValueType::Float => {
                let value = vss.exact_float()? as f32;
                value.is_finite().then_some(TypedValue::Float(value))
            }
            ValueType::Int32 => Some(TypedValue::Int32(vss.integer()?.try_into().ok()?)),
            ValueType::Int64 => Some(TypedValue::Int64(vss.integer()?)),
        }
    }

    /// The AAOS value for a VSS value, or `None` if it cannot be converted safely.
    pub fn convert(&self, value: &TypedValue, timestamp_ns: i64) -> Option<vhal::VehiclePropValue> {
        let x = match value {
            TypedValue::Float(v) => f64::from(*v),
            TypedValue::Double(v) => *v,
            TypedValue::Int32(v) => f64::from(*v),
            TypedValue::Int64(v) if v.unsigned_abs() <= (1 << 53) => *v as f64,
            TypedValue::Uint32(v) => f64::from(*v),
            TypedValue::Uint64(v) if *v <= (1 << 53) => *v as f64,
            _ => return None,
        };
        if !x.is_finite() {
            return None;
        }
        let y = if self.values.is_empty() {
            x * self.scale + self.offset
        } else {
            if x.fract() != 0.0 || x < i64::MIN as f64 || x >= -(i64::MIN as f64) {
                return None;
            }
            *self.values.get(&(x as i64))? as f64
        };
        if !y.is_finite() {
            return None;
        }
        let mut out = vhal::VehiclePropValue {
            timestamp: timestamp_ns,
            area_id: self.area,
            prop: self.prop,
            status: vhal::VehiclePropertyStatus::Available as i32,
            ..Default::default()
        };
        match self.value_type {
            ValueType::Float if (y as f32).is_finite() => out.float_values = vec![y as f32],
            ValueType::Int32
                if y.round() >= f64::from(i32::MIN) && y.round() <= f64::from(i32::MAX) =>
            {
                out.int32_values = vec![y.round() as i32];
            }
            ValueType::Int64 if y.round() >= i64::MIN as f64 && y.round() < -(i64::MIN as f64) => {
                out.int64_values = vec![y.round() as i64];
            }
            _ => return None,
        }
        Some(out)
    }
}

/// Keep integer payloads exact when no floating-point conversion is required.
enum WriteNumber {
    Integer(i64),
    Float(f64),
}

impl WriteNumber {
    fn exact_float(&self) -> Option<f64> {
        match *self {
            Self::Float(value) if value.is_finite() => Some(value),
            Self::Integer(value) if value.unsigned_abs() <= (1 << 53) => Some(value as f64),
            _ => None,
        }
    }

    fn integer(&self) -> Option<i64> {
        match *self {
            Self::Integer(value) => Some(value),
            Self::Float(value)
                if value.fract() == 0.0
                    && value >= i64::MIN as f64
                    && value < -(i64::MIN as f64) =>
            {
                Some(value as i64)
            }
            Self::Float(_) => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn default_mapping() -> Mapping {
        Mapping::parse(include_str!("../mappings/default.yaml")).unwrap()
    }

    #[test]
    fn the_default_mapping_parses_with_hex_ids() {
        let m = default_mapping();
        let speed = &m.properties[0];
        assert_eq!(speed.name, "PERF_VEHICLE_SPEED");
        assert_eq!(speed.prop, 0x1160_0207);
        assert_eq!(speed.area, 0);
    }

    #[test]
    fn vehicle_speed_converts_from_km_per_h_to_m_per_s() {
        let m = default_mapping();
        let v = m.properties[0]
            .convert(&TypedValue::Float(72.0), 7)
            .unwrap();
        assert_eq!(v.prop, 0x1160_0207);
        assert_eq!(v.timestamp, 7);
        assert!(
            (v.float_values[0] - 20.0).abs() < 1e-4,
            "{:?}",
            v.float_values
        );
    }

    #[test]
    fn an_integer_vss_value_fills_a_float_property() {
        let m = default_mapping();
        let rpm = m
            .properties
            .iter()
            .find(|p| p.name == "ENGINE_RPM")
            .unwrap();
        let v = rpm.convert(&TypedValue::Uint32(3000), 0).unwrap();
        assert_eq!(v.float_values, vec![3000.0]);
    }

    #[test]
    fn a_string_vss_value_does_not_convert() {
        let m = default_mapping();
        assert!(
            m.properties[0]
                .convert(&TypedValue::String("fast".into()), 0)
                .is_none()
        );
    }

    #[test]
    fn non_finite_and_out_of_range_values_are_not_reported_as_available() {
        let mut property = default_mapping().properties[0].clone();
        for value in [f64::NAN, f64::INFINITY, f64::MAX] {
            assert!(property.convert(&TypedValue::Double(value), 0).is_none());
        }
        property.scale = 1.0;
        property.value_type = super::ValueType::Int32;
        assert!(
            property
                .convert(&TypedValue::Double(f64::from(i32::MAX) + 1.0), 0)
                .is_none()
        );
        property.value_type = super::ValueType::Int64;
        assert!(property.convert(&TypedValue::Uint64(u64::MAX), 0).is_none());
    }

    #[test]
    fn a_vss_gear_maps_to_the_aaos_gear_enum() {
        let m = default_mapping();
        let gear = m
            .properties
            .iter()
            .find(|p| p.name == "GEAR_SELECTION")
            .unwrap();
        let park = gear.convert(&TypedValue::Int32(126), 0).unwrap();
        assert_eq!(park.int32_values, vec![0x0004]);
        let reverse = gear.convert(&TypedValue::Int32(-1), 0).unwrap();
        assert_eq!(reverse.int32_values, vec![0x0002]);
        assert!(
            gear.convert(&TypedValue::Int32(55), 0).is_none(),
            "unlisted gear"
        );
        assert_eq!(
            gear.config().config_array,
            vec![0x0001, 0x0002, 0x0004, 0x0008]
        );
    }

    #[test]
    fn writable_mappings_advertise_access_and_invert_units() {
        let mapping = Mapping::parse(
            "properties:\n  - {name: Fixture, prop: 1, vss: Vehicle.Fixture, type: float, access: read_write, scale: 2, offset: 10, change_mode: on_change}",
        )
        .unwrap();
        let property = &mapping.properties[0];
        let config = property.config();
        assert_eq!(config.access, vhal::VehiclePropertyAccess::ReadWrite as i32);
        assert_eq!(config.area_configs[0].access, config.access);
        let mut value = vhal::VehiclePropValue {
            float_values: vec![22.0],
            ..Default::default()
        };
        assert_eq!(property.to_actuation(&value), Some(TypedValue::Float(6.0)));
        value.int32_values.push(1);
        assert_eq!(property.to_actuation(&value), None);
        value.int32_values.clear();
        value.float_values[0] = f32::NAN;
        assert_eq!(property.to_actuation(&value), None);
        assert_eq!(
            default_mapping()
                .properties
                .iter()
                .filter(|p| p.access == Access::ReadWrite)
                .count(),
            1
        );
    }

    #[test]
    fn actuator_enum_uses_the_inverse_mapping_and_the_vss_type() {
        let mapping = Mapping::parse(
            "properties:\n  - {name: Fixture, prop: 1, vss: Vehicle.Fixture, type: int64, write_type: int32, access: read_write, values: {126: 4, -1: 2}, change_mode: on_change}",
        )
        .unwrap();
        let property = &mapping.properties[0];
        let mut value = vhal::VehiclePropValue {
            int64_values: vec![4],
            ..Default::default()
        };
        assert_eq!(property.to_actuation(&value), Some(TypedValue::Int32(126)));
        value.int64_values[0] = i64::MAX;
        assert_eq!(property.to_actuation(&value), None);
    }

    #[test]
    fn writable_mapping_rejects_ambiguous_or_non_invertible_conversions() {
        for options in ["scale: 0", "values: {1: 2, 3: 2}", "offset: .inf"] {
            let text = format!(
                "properties:\n  - {{name: Fixture, prop: 1, vss: Vehicle.Fixture, type: int32, access: read_write, change_mode: on_change, {options}}}"
            );
            assert!(matches!(
                Mapping::parse(&text),
                Err(MappingError::WriteConversion { .. })
            ));
        }
    }

    #[test]
    fn actuator_integers_do_not_round_or_saturate() {
        let mapping = Mapping::parse(
            "properties:\n  - {name: Fixture, prop: 1, vss: Vehicle.Fixture, type: int64, access: read_write, change_mode: on_change}",
        )
        .unwrap();
        let mut property = mapping.properties[0].clone();
        let mut value = vhal::VehiclePropValue {
            int64_values: vec![i64::MAX],
            ..Default::default()
        };
        assert_eq!(
            property.to_actuation(&value),
            Some(TypedValue::Int64(i64::MAX))
        );
        property.write_type = Some(ValueType::Int32);
        assert_eq!(property.to_actuation(&value), None);
        value.int64_values[0] = 3;
        property.scale = 2.0;
        assert_eq!(property.to_actuation(&value), None);
    }

    #[test]
    fn hvac_demo_rounds_in_range_and_rejects_out_of_range() {
        let mapping = default_mapping();
        let hvac = mapping
            .properties
            .iter()
            .find(|p| p.name == "HVAC_TEMPERATURE_SET")
            .unwrap();
        let mut value = vhal::VehiclePropValue::default();
        for (requested, expected) in [(16.0, 16.0), (22.4, 22.0), (22.7, 23.0), (28.0, 28.0)] {
            value.float_values = vec![requested];
            assert_eq!(hvac.to_actuation(&value), Some(TypedValue::Float(expected)));
        }
        for requested in [8.0, 32.0] {
            value.float_values = vec![requested];
            assert_eq!(hvac.to_actuation(&value), None);
        }
    }

    #[test]
    fn float_range_requires_finite_valid_bounds_and_step() {
        for range in [
            "min_float: 16",
            "min_float: 16, max_float: 28, float_step: 0",
            "min_float: .nan, max_float: 28, float_step: 1",
            "min_float: 16, max_float: 28, float_step: 5",
        ] {
            let text = format!(
                "properties:\n  - {{name: Fixture, prop: 1, vss: Vehicle.Fixture, type: float, change_mode: on_change, {range}}}"
            );
            assert!(matches!(
                Mapping::parse(&text),
                Err(MappingError::FloatRange { .. })
            ));
        }
    }

    #[test]
    fn duplicate_rows_are_refused() {
        let text = "properties:\n  - {name: A, prop: 1, vss: X, type: float, change_mode: on_change}\n  - {name: B, prop: 1, vss: Y, type: float, change_mode: on_change}\n";
        assert!(matches!(
            Mapping::parse(text),
            Err(MappingError::Duplicate { prop: 1, area: 0 })
        ));
    }

    #[test]
    fn areas_of_one_property_share_one_config() {
        let mapping = Mapping::parse(
            "properties:
  - {name: Other, prop: 2, vss: C, type: float, change_mode: on_change}
  - {name: Right, prop: 1, area: 4, vss: B, type: float, access: read_write, change_mode: on_change, min_float: 18, max_float: 26, float_step: 1}
  - {name: Left, prop: 1, area: 1, vss: A, type: float, access: read_write, change_mode: on_change, min_float: 16, max_float: 28, float_step: 1}",
        )
        .unwrap();
        let configs = prop_configs(&mapping.properties);
        assert_eq!(configs.iter().map(|c| c.prop).collect::<Vec<_>>(), [1, 2]);
        let areas: Vec<_> = configs[0]
            .area_configs
            .iter()
            .map(|a| (a.area_id, a.min_float_value, a.max_float_value))
            .collect();
        assert_eq!(areas, [(1, 16.0, 28.0), (4, 18.0, 26.0)]);
        assert_eq!(
            configs[0].access,
            vhal::VehiclePropertyAccess::ReadWrite as i32
        );
        assert_eq!(configs[1].area_configs.len(), 1);
    }

    #[test]
    fn a_property_with_a_read_only_area_is_read_only_overall() {
        let read = vhal::VehiclePropertyAccess::Read as i32;
        let read_write = vhal::VehiclePropertyAccess::ReadWrite as i32;
        for (left, right, expected) in [
            ("read", "read_write", [read, read_write]),
            ("read_write", "read", [read_write, read]),
        ] {
            let mapping = Mapping::parse(&format!(
                "properties:
  - {{name: Left, prop: 1, area: 1, vss: A, type: float, access: {left}, change_mode: on_change}}
  - {{name: Right, prop: 1, area: 4, vss: B, type: float, access: {right}, change_mode: on_change}}"
            ))
            .unwrap();
            let configs = prop_configs(&mapping.properties);
            assert_eq!(configs.len(), 1);
            assert_eq!(configs[0].access, read);
            let areas: Vec<_> = configs[0].area_configs.iter().map(|a| a.access).collect();
            assert_eq!(areas, expected);
        }
    }

    #[test]
    fn areas_of_one_property_cannot_disagree_on_property_fields() {
        for right in [
            "type: int32, change_mode: continuous, min_sample_rate: 1, max_sample_rate: 10",
            "type: float, change_mode: on_change, min_sample_rate: 1, max_sample_rate: 10",
            "type: float, change_mode: continuous, min_sample_rate: 2, max_sample_rate: 10",
            "type: float, change_mode: continuous, min_sample_rate: 1, max_sample_rate: 5",
            "type: float, change_mode: continuous, min_sample_rate: 1, max_sample_rate: 10, config_array: [1]",
        ] {
            let text = format!(
                "properties:
  - {{name: Left, prop: 1, area: 1, vss: A, type: float, change_mode: continuous, min_sample_rate: 1, max_sample_rate: 10}}
  - {{name: Right, prop: 1, area: 4, vss: B, {right}}}"
            );
            assert!(
                matches!(
                    Mapping::parse(&text),
                    Err(MappingError::AreaMismatch { prop: 1, .. })
                ),
                "{right}"
            );
        }
    }

    #[test]
    fn a_continuous_row_needs_sample_rates() {
        let text =
            "properties:\n  - {name: A, prop: 1, vss: X, type: float, change_mode: continuous}\n";
        assert!(matches!(
            Mapping::parse(text),
            Err(MappingError::SampleRate { .. })
        ));
    }
}
