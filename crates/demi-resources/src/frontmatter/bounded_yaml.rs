//! Full-document validation before metadata extraction, including values Serde would ignore.
//! An early streaming pass bounds syntactic complexity before the Serde parser buffers events.
//! Our seed bounds recursive deserialization and expanded alias allocations; no ignored-any
//! visitor or unbounded `Value::deserialize` is used. Values are retained only during validation
//! so even complex mapping keys can be compared using the YAML library's own equality/hash.

mod events;

use std::fmt;

use serde::de::{
    self, DeserializeSeed, Deserializer, EnumAccess, MapAccess, SeqAccess, VariantAccess, Visitor,
};
use serde_yaml_ng::{
    Mapping, Value,
    value::{Tag, TaggedValue},
};

const MAX_DEPTH: usize = 32;
const MAX_NODES: usize = 1024;
const MAX_SCALAR_BYTES: usize = 32 * 1024;

struct Budget {
    nodes: usize,
    scalar_bytes: usize,
}

impl Budget {
    fn scalar<E: de::Error>(&mut self, bytes: usize) -> Result<(), E> {
        self.scalar_bytes = self
            .scalar_bytes
            .checked_sub(bytes)
            .ok_or_else(|| E::custom("YAML scalar budget exceeded"))?;
        Ok(())
    }
}

struct Seed<'a> {
    budget: &'a mut Budget,
    depth: usize,
}

pub(super) fn validate(header: &str) -> Result<(), serde_yaml_ng::Error> {
    events::check(header).map_err(|_| {
        <serde_yaml_ng::Error as de::Error>::custom("YAML syntax or complexity denied")
    })?;
    let mut budget = Budget {
        nodes: MAX_NODES,
        scalar_bytes: MAX_SCALAR_BYTES,
    };
    Seed {
        budget: &mut budget,
        depth: 0,
    }
    .deserialize(serde_yaml_ng::Deserializer::from_str(header))?;
    Ok(())
}

impl<'de> DeserializeSeed<'de> for Seed<'_> {
    type Value = Value;

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<Value, D::Error> {
        if self.depth > MAX_DEPTH || self.budget.nodes == 0 {
            return Err(de::Error::custom("YAML complexity budget exceeded"));
        }
        self.budget.nodes -= 1;
        deserializer.deserialize_any(self)
    }
}

impl<'de> Visitor<'de> for Seed<'_> {
    type Value = Value;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("bounded YAML with unique mapping keys")
    }

    fn visit_bool<E: de::Error>(self, value: bool) -> Result<Value, E> {
        Ok(Value::Bool(value))
    }

    fn visit_i64<E: de::Error>(self, value: i64) -> Result<Value, E> {
        Ok(Value::Number(value.into()))
    }

    fn visit_u64<E: de::Error>(self, value: u64) -> Result<Value, E> {
        Ok(Value::Number(value.into()))
    }

    fn visit_f64<E: de::Error>(self, value: f64) -> Result<Value, E> {
        Ok(Value::Number(value.into()))
    }

    fn visit_str<E: de::Error>(self, value: &str) -> Result<Value, E> {
        self.budget.scalar(value.len())?;
        Ok(Value::String(value.to_owned()))
    }

    fn visit_string<E: de::Error>(self, value: String) -> Result<Value, E> {
        self.budget.scalar(value.len())?;
        Ok(Value::String(value))
    }

    fn visit_unit<E: de::Error>(self) -> Result<Value, E> {
        Ok(Value::Null)
    }

    fn visit_none<E: de::Error>(self) -> Result<Value, E> {
        Ok(Value::Null)
    }

    fn visit_some<D: Deserializer<'de>>(self, deserializer: D) -> Result<Value, D::Error> {
        Seed {
            budget: self.budget,
            depth: self.depth + 1,
        }
        .deserialize(deserializer)
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut data: A) -> Result<Value, A::Error> {
        let mut values = Vec::new();
        while let Some(value) = data.next_element_seed(Seed {
            budget: self.budget,
            depth: self.depth + 1,
        })? {
            values.push(value);
        }
        Ok(Value::Sequence(values))
    }

    fn visit_map<A: MapAccess<'de>>(self, mut data: A) -> Result<Value, A::Error> {
        let mut values = Mapping::new();
        while let Some(key) = data.next_key_seed(Seed {
            budget: self.budget,
            depth: self.depth + 1,
        })? {
            if values.contains_key(&key) {
                return Err(de::Error::custom("duplicate YAML mapping key"));
            }
            let value = data.next_value_seed(Seed {
                budget: self.budget,
                depth: self.depth + 1,
            })?;
            values.insert(key, value);
        }
        Ok(Value::Mapping(values))
    }

    fn visit_enum<A: EnumAccess<'de>>(self, data: A) -> Result<Value, A::Error> {
        let (tag, contents) = data.variant::<String>()?;
        self.budget.scalar(tag.len())?;
        let value = contents.newtype_variant_seed(Seed {
            budget: self.budget,
            depth: self.depth + 1,
        })?;
        Ok(Value::Tagged(Box::new(TaggedValue {
            tag: Tag::new(tag),
            value,
        })))
    }
}
