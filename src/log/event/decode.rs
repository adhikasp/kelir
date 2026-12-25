//! Decoding one log line straight into its event, without buffering the line's values first.
use serde::de::value::{CowStrDeserializer, MapAccessDeserializer, MapDeserializer};
use serde::de::{
    Deserialize, DeserializeSeed, Deserializer, EnumAccess, Error, IntoDeserializer, MapAccess,
    VariantAccess, Visitor,
};
use serde_json::Value;
use std::borrow::Cow;

use super::types::EventBodyWire;
use crate::log::event::*;

/// The envelope fields, which may stand anywhere in the line.
#[derive(Default)]
struct Envelope {
    seq: Option<u64>,
    ts: Option<String>,
    tok: Option<u64>,
    ctx: Option<u64>,
}

enum Key<'de> {
    Seq,
    Ts,
    Tok,
    Ctx,
    Type,
    Body(Cow<'de, str>),
}

impl<'de> Deserialize<'de> for Key<'de> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct KeyVisitor;
        impl<'de> Visitor<'de> for KeyVisitor {
            type Value = Key<'de>;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("a field name")
            }
            fn visit_borrowed_str<E: Error>(self, key: &'de str) -> Result<Key<'de>, E> {
                Ok(envelope_key(key).unwrap_or(Key::Body(Cow::Borrowed(key))))
            }
            fn visit_str<E: Error>(self, key: &str) -> Result<Key<'de>, E> {
                Ok(envelope_key(key).unwrap_or_else(|| Key::Body(Cow::Owned(key.to_string()))))
            }
        }
        deserializer.deserialize_identifier(KeyVisitor)
    }
}

fn envelope_key<'de>(key: &str) -> Option<Key<'de>> {
    Some(match key {
        "seq" => Key::Seq,
        "ts" => Key::Ts,
        "tok" => Key::Tok,
        "ctx" => Key::Ctx,
        "type" => Key::Type,
        _ => return None,
    })
}

impl Envelope {
    /// Take one envelope value; a key of the body comes back for the caller.
    fn take<'de, A: MapAccess<'de>>(
        &mut self,
        key: Key<'de>,
        map: &mut A,
    ) -> Result<Option<Cow<'de, str>>, A::Error> {
        match key {
            Key::Seq => self.seq = Some(map.next_value()?),
            Key::Ts => self.ts = Some(map.next_value()?),
            Key::Tok => self.tok = map.next_value()?,
            Key::Ctx => self.ctx = map.next_value()?,
            Key::Type => return Err(A::Error::duplicate_field("type")),
            Key::Body(name) => return Ok(Some(name)),
        }
        Ok(None)
    }
}

impl<'de> Deserialize<'de> for LogEvent {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct LineVisitor;
        impl<'de> Visitor<'de> for LineVisitor {
            type Value = LogEvent;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("a log event")
            }
            fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<LogEvent, A::Error> {
                line(map)
            }
        }
        deserializer.deserialize_map(LineVisitor)
    }
}

fn line<'de, A: MapAccess<'de>>(mut map: A) -> Result<LogEvent, A::Error> {
    let mut envelope = Envelope::default();
    let body = body(&mut map, &mut envelope)?;
    Ok(LogEvent {
        seq: envelope.seq.ok_or_else(|| A::Error::missing_field("seq"))?,
        ts: envelope.ts.ok_or_else(|| A::Error::missing_field("ts"))?,
        tok: envelope.tok,
        ctx: envelope.ctx,
        body,
    })
}

fn body<'de, A: MapAccess<'de>>(
    map: &mut A,
    envelope: &mut Envelope,
) -> Result<EventBody, A::Error> {
    // Fields of the body that came before the type said what they are. kelir never writes a line
    // that way, but a line is JSON and its order means nothing.
    let mut early: Vec<(String, Value)> = Vec::new();
    let tag: String = loop {
        match map.next_key()? {
            None => return Err(A::Error::missing_field("type")),
            Some(Key::Type) => break map.next_value()?,
            Some(key) => {
                if let Some(name) = envelope.take(key, map)? {
                    early.push((name.into_owned(), map.next_value()?));
                }
            }
        }
    };
    let mut rest = Rest { map, envelope };
    if early.is_empty() {
        return EventBodyWire::deserialize(Tagged { tag, map: rest });
    }
    while let Some(name) = rest.next_key::<String>()? {
        early.push((name, rest.next_value()?));
    }
    let map = MapDeserializer::new(early.into_iter());
    EventBodyWire::deserialize(Tagged { tag, map }).map_err(A::Error::custom::<serde_json::Error>)
}

/// Tests write bodies as JSON without an envelope.
#[cfg(test)]
impl<'de> Deserialize<'de> for EventBody {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct BodyVisitor;
        impl<'de> Visitor<'de> for BodyVisitor {
            type Value = EventBody;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("an event body")
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<EventBody, A::Error> {
                body(&mut map, &mut Envelope::default())
            }
        }
        deserializer.deserialize_map(BodyVisitor)
    }
}

/// The line after its type: the body's fields, with envelope fields set aside.
struct Rest<'a, A> {
    map: &'a mut A,
    envelope: &'a mut Envelope,
}

impl<'de, A: MapAccess<'de>> MapAccess<'de> for Rest<'_, A> {
    type Error = A::Error;

    fn next_key_seed<K: DeserializeSeed<'de>>(
        &mut self,
        seed: K,
    ) -> Result<Option<K::Value>, A::Error> {
        while let Some(key) = self.map.next_key()? {
            if let Some(name) = self.envelope.take(key, self.map)? {
                let name: CowStrDeserializer<'de, A::Error> = name.into_deserializer();
                return seed.deserialize(name).map(Some);
            }
        }
        Ok(None)
    }

    fn next_value_seed<V: DeserializeSeed<'de>>(&mut self, seed: V) -> Result<V::Value, A::Error> {
        self.map.next_value_seed(seed)
    }
}

/// A body whose variant was named beside its fields, presented as an externally tagged enum.
struct Tagged<M> {
    tag: String,
    map: M,
}

impl<'de, M: MapAccess<'de>> Deserializer<'de> for Tagged<M> {
    type Error = M::Error;

    fn deserialize_any<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, M::Error> {
        visitor.visit_enum(self)
    }

    serde::forward_to_deserialize_any! {
        bool i8 i16 i32 i64 i128 u8 u16 u32 u64 u128 f32 f64 char str string bytes byte_buf option
        unit unit_struct newtype_struct seq tuple tuple_struct map struct enum identifier
        ignored_any
    }
}

impl<'de, M: MapAccess<'de>> EnumAccess<'de> for Tagged<M> {
    type Error = M::Error;
    type Variant = Fields<M>;

    fn variant_seed<V: DeserializeSeed<'de>>(
        self,
        seed: V,
    ) -> Result<(V::Value, Fields<M>), M::Error> {
        let variant = seed.deserialize(self.tag.into_deserializer())?;
        Ok((variant, Fields(self.map)))
    }
}

struct Fields<M>(M);

impl<'de, M: MapAccess<'de>> VariantAccess<'de> for Fields<M> {
    type Error = M::Error;

    fn unit_variant(self) -> Result<(), M::Error> {
        Err(M::Error::custom("an event type without fields"))
    }

    fn newtype_variant_seed<T: DeserializeSeed<'de>>(self, seed: T) -> Result<T::Value, M::Error> {
        seed.deserialize(MapAccessDeserializer::new(self.0))
    }

    fn tuple_variant<V: Visitor<'de>>(self, _: usize, _: V) -> Result<V::Value, M::Error> {
        Err(M::Error::custom("an event type with unnamed fields"))
    }

    fn struct_variant<V: Visitor<'de>>(
        self,
        _: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value, M::Error> {
        visitor.visit_map(self.0)
    }
}
