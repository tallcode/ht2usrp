//! Model profiles and product IDs from GAIA GET_DEV_INFO.
//! A Bluetooth name, hardware revision or firmware version is not a product ID.
use serde::Deserialize;
use std::{collections::BTreeMap, fmt, str::FromStr};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
pub enum Model {
    #[serde(rename = "vr-n7500", alias = "VR-N7500")]
    VrN7500,
    #[serde(rename = "vr-n7600", alias = "VR-N7600")]
    VrN7600,
}

impl Model {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::VrN7500 => "vr-n7500",
            Self::VrN7600 => "vr-n7600",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::VrN7500 => "VR-N7500",
            Self::VrN7600 => "VR-N7600",
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ModelDetection {
    #[default]
    Unknown,
    Identified(Model),
    Unsupported,
}

impl ModelDetection {
    pub fn label(self) -> &'static str {
        match self {
            Self::Identified(model) => model.label(),
            Self::Unknown => "unknown",
            Self::Unsupported => "unsupported",
        }
    }
}

/// The compact reply has different offsets and a one-byte product namespace.
/// Never interpret its hardware revision as a second product byte.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum ProductId {
    Full(u16),
    Compact(u8),
}

impl fmt::Display for ProductId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Full(n) => write!(f, "0x{n:04x}"),
            Self::Compact(n) => write!(f, "compact-0x{n:02x}"),
        }
    }
}

impl FromStr for ProductId {
    type Err = String;
    fn from_str(key: &str) -> Result<Self, Self::Err> {
        let invalid =
            || format!("invalid [model_map] key {key:?}, expected 0xHHHH or compact-0xHH");
        let (compact, digits) = match key.strip_prefix("compact-0x") {
            Some(hex) => (true, hex),
            None => (false, key.strip_prefix("0x").ok_or_else(invalid)?),
        };
        if !digits.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(invalid());
        }
        match (compact, digits.len()) {
            (true, 2) => u8::from_str_radix(digits, 16)
                .map(Self::Compact)
                .map_err(|_| invalid()),
            (false, 4) => u16::from_str_radix(digits, 16)
                .map(Self::Full)
                .map_err(|_| invalid()),
            _ => Err(invalid()),
        }
    }
}

/// Applies to both roles. The operator can override or extend the built-in
/// mapping, or pin a single radio with its own explicit model.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(try_from = "BTreeMap<String, Model>")]
pub struct ModelMap(BTreeMap<ProductId, Model>);

impl Default for ModelMap {
    fn default() -> Self {
        // Register only verified product IDs.
        Self(BTreeMap::from([
            (ProductId::Full(1), Model::VrN7500),
            (ProductId::Full(0x0107), Model::VrN7600),
        ]))
    }
}

impl TryFrom<BTreeMap<String, Model>> for ModelMap {
    type Error = String;
    fn try_from(rows: BTreeMap<String, Model>) -> Result<Self, Self::Error> {
        let mut parsed = BTreeMap::new();
        for (key, model) in rows {
            let product = key.parse::<ProductId>()?;
            if parsed.insert(product, model).is_some() {
                return Err(format!("duplicate [model_map] product {product}"));
            }
        }
        let mut map = Self::default();
        map.0.extend(parsed);
        Ok(map)
    }
}

impl ModelMap {
    pub fn detect(&self, product: ProductId) -> ModelDetection {
        if let Some(&model) = self.0.get(&product) {
            return ModelDetection::Identified(model);
        }
        match product {
            // 0x0002 is the VR-N76 handheld.
            ProductId::Full(2..=5 | 0x0302 | 0x1002) => ModelDetection::Unsupported,
            _ => ModelDetection::Unknown,
        }
    }

    pub fn entries(&self) -> impl Iterator<Item = (ProductId, Model)> + '_ {
        self.0.iter().map(|(&id, &model)| (id, model))
    }

    pub fn toml_section(&self) -> String {
        let mut text = String::from("[model_map]\n");
        for (id, model) in self.entries() {
            text.push_str(&format!("{id} = \"{}\"\n", model.as_str()));
        }
        text
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use Model::{VrN7500, VrN7600};
    use ModelDetection::{Identified, Unknown, Unsupported};
    use ProductId::{Compact, Full};

    #[test]
    fn only_verified_products_have_default_profiles() {
        let map = ModelMap::default();
        assert_eq!(map.detect(Full(1)), Identified(VrN7500));
        assert_eq!(map.detect(Full(0x0107)), Identified(VrN7600));
        assert_eq!(map.detect(Compact(7)), Unknown);
        assert_eq!(map.detect(Full(2)), Unsupported);
        for product in [Full(0), Full(0x7600), Compact(0), Compact(1)] {
            assert_eq!(map.detect(product), Unknown);
        }
    }

    #[test]
    fn wizard_lists_the_default_product_and_allows_an_explicit_override() {
        assert!(ModelMap::default()
            .toml_section()
            .contains("0x0107 = \"vr-n7600\""));
        let custom: ModelMap = toml::from_str("0x0107 = 'vr-n7500'").unwrap();
        assert_eq!(custom.detect(Full(0x0107)), Identified(VrN7500));
    }

    #[test]
    fn table_uses_the_same_keys_as_the_log_and_round_trips() {
        let map: ModelMap =
            toml::from_str("0x12Ab = 'vr-n7600'\ncompact-0x01 = 'vr-n7600'").unwrap();
        assert_eq!(map.detect(Full(1)), Identified(VrN7500));
        assert_eq!(map.detect(Full(0x12ab)), Identified(VrN7600));
        assert_eq!(map.detect(Compact(1)), Identified(VrN7600));
        assert_eq!(map.detect(Compact(0xab)), Unknown);
        for product in [Full(1), Full(0x12ab), Compact(1)] {
            assert_eq!(product.to_string().parse(), Ok(product));
        }
        let text = format!(
            "mode='simplex'\n[rx]\naddress='AA:BB:CC:DD:EE:01'\n{}",
            map.toml_section()
        );
        let cfg = crate::config::StationConfig::parse(&text).unwrap();
        assert_eq!(cfg.model_map, map);
        assert!(!cfg.tx_enabled);
    }

    #[test]
    fn reject_ambiguous_or_invalid_mappings() {
        for key in [
            "1",
            "0x01",
            "0x+001",
            "compact-0x0001",
            "0xGGGG",
            "VR-N7600",
        ] {
            assert!(
                toml::from_str::<ModelMap>(&format!("'{key}' = 'vr-n7600'")).is_err(),
                "{key}"
            );
        }
        assert!(toml::from_str::<ModelMap>("0x000a = 'vr-n7500'\n0x000A = 'vr-n7600'").is_err());
        assert!(toml::from_str::<ModelMap>("0x1234 = 'vr-n76'").is_err());
    }
}
