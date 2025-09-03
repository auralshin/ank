use serde::{Deserialize, Deserializer, Serialize, Serializer};
#[cfg(feature = "ts-bindings")]
use ts_rs::TS;

mod serde_str {
    use super::*;
    pub fn serialize<T: ToString, S: Serializer>(x: &T, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&x.to_string())
    }
    pub fn deserialize<'de, T, D>(d: D) -> Result<T, D::Error>
    where
        T: std::str::FromStr,
        T::Err: std::fmt::Display,
        D: Deserializer<'de>,
    {
        let s = String::deserialize(d)?;
        s.parse::<T>().map_err(serde::de::Error::custom)
    }
}

#[cfg_attr(feature = "ts-bindings", derive(TS))]
#[cfg_attr(feature = "ts-bindings", ts(export, type = "string"))]
#[derive(Clone, Copy, Debug, Default, PartialEq, PartialOrd, Eq, Hash, Serialize, Deserialize)]
pub struct U64S(#[serde(with = "serde_str")] pub u64);

#[cfg_attr(feature = "ts-bindings", derive(TS))]
#[cfg_attr(feature = "ts-bindings", ts(export, type = "string"))]
#[derive(Clone, Copy, Debug, Default, PartialEq, PartialOrd, Eq, Hash, Serialize, Deserialize)]
pub struct U128S(#[serde(with = "serde_str")] pub u128);

#[cfg_attr(feature = "ts-bindings", derive(TS))]
#[cfg_attr(feature = "ts-bindings", ts(export, type = "string"))]
#[derive(Clone, Copy, Debug, Default, PartialEq, PartialOrd, Eq, Hash, Serialize, Deserialize)]
pub struct I128S(#[serde(with = "serde_str")] pub i128);
