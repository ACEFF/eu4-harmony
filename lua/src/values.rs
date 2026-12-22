//! Values between Lua and JSON: an extension's save data, `json.encode` and
//! `json.decode`, a capability's arguments and its answer.
//!
//! JSON holds a table whose keys are all strings as an object and a sequence
//! as an array; integers stay 64-bit. A function, a userdata, a table with
//! keys of both kinds or with a cycle cannot be written. A date is a table
//! of `year`, `month` and `day` with the date metatable, which compares with
//! `<` and `==` and writes `1444.11.11` by `tostring`.
//!
//! Typed capability answers serialize straight into Lua values via
//! [`serialize_to_lua`] without building an intermediate `serde_json::Value`
//! tree, producing the same Lua values and date metatables as [`to_lua`] over
//! `serde_json::to_value`.
use mlua::{Lua, String as LuaString, Table, Value as LuaValue};
use serde::de::{self, DeserializeOwned, Deserializer, EnumAccess, IntoDeserializer, MapAccess, SeqAccess, VariantAccess, Visitor};
use serde::ser::{
    self, Serialize, SerializeMap, SerializeSeq, SerializeStruct, SerializeStructVariant, SerializeTuple, SerializeTupleStruct, SerializeTupleVariant,
    Serializer,
};
use serde_json::{Map, Number, Value};
use std::{cell::OnceCell, fmt, io::Write};

/// The deepest a table may nest to be written: deeper is taken as a cycle.
const DEEPEST: usize = 200;

/// The registry's name for the date metatable.
const DATE: &str = "eu4harmony.date";

/// A Lua value as JSON, or why it cannot be one.
pub fn to_json(value: &LuaValue) -> Result<Value, String> {
    json_at(value, 0)
}

fn json_at(value: &LuaValue, depth: usize) -> Result<Value, String> {
    if depth > DEEPEST {
        return Err(format!("tables nested more than {DEEPEST} deep, or a table that holds itself"));
    }
    Ok(match value {
        LuaValue::Nil => Value::Null,
        LuaValue::Boolean(b) => Value::Bool(*b),
        LuaValue::Integer(i) => Value::Number((*i).into()),
        LuaValue::Number(n) => Number::from_f64(*n).map(Value::Number).ok_or_else(|| format!("{n} is not a number JSON can hold"))?,
        LuaValue::String(s) => Value::String(s.to_str().map_err(|_| "a string that is not UTF-8".to_string())?.to_string()),
        LuaValue::Table(t) => table_json(t, depth)?,
        other => return Err(format!("a {} cannot be written", other.type_name())),
    })
}

fn table_json(table: &Table, depth: usize) -> Result<Value, String> {
    let length = table.raw_len();
    let mut count = 0;
    let mut strings = Map::new();
    let mut integers = false;
    let mut in_sequence = true;
    for pair in table.pairs::<LuaValue, LuaValue>() {
        let (key, value) = pair.map_err(|e| e.to_string())?;
        count += 1;
        match key {
            LuaValue::String(s) => {
                let key = s.to_str().map_err(|_| "a key that is not UTF-8".to_string())?.to_string();
                strings.insert(key, json_at(&value, depth + 1)?);
            }
            LuaValue::Integer(k) => {
                integers = true;
                if k < 1 || (k as usize) > length {
                    in_sequence = false;
                }
            }
            other => return Err(format!("a table with a {} key", other.type_name())),
        }
    }
    match (integers, strings.is_empty()) {
        (false, _) => Ok(Value::Object(strings)),
        (true, true) if in_sequence && count == length => {
            (1..=length).map(|i| json_at(&table.raw_get(i).map_err(|e| e.to_string())?, depth + 1)).collect::<Result<_, _>>().map(Value::Array)
        }
        (true, true) => Err("a table whose integer keys are not a sequence from 1".to_string()),
        (true, false) => Err("a table with both string and integer keys".to_string()),
    }
}

/// JSON as a Lua value; an object of `year`, `month` and `day` alone is a
/// date.
pub fn to_lua(lua: &Lua, value: &Value) -> mlua::Result<LuaValue> {
    Ok(match value {
        Value::Null => LuaValue::Nil,
        Value::Bool(b) => LuaValue::Boolean(*b),
        Value::Number(n) => match n.as_i64() {
            Some(i) => LuaValue::Integer(i),
            None => LuaValue::Number(n.as_f64().unwrap_or(f64::NAN)),
        },
        Value::String(s) => LuaValue::String(lua.create_string(s)?),
        Value::Array(items) => {
            let table = lua.create_table_with_capacity(items.len(), 0)?;
            for (i, item) in items.iter().enumerate() {
                table.raw_set(i + 1, to_lua(lua, item)?)?;
            }
            LuaValue::Table(table)
        }
        Value::Object(fields) => {
            let table = lua.create_table_with_capacity(0, fields.len())?;
            for (key, field) in fields {
                table.raw_set(key.as_str(), to_lua(lua, field)?)?;
            }
            if fields.len() == 3 && ["year", "month", "day"].iter().all(|k| fields.get(*k).is_some_and(Value::is_i64)) {
                table.set_metatable(Some(date_metatable(lua)?))?;
            }
            LuaValue::Table(table)
        }
    })
}

/// The metatable every date shares: `<`, `<=` and `==` by year, month and
/// day; `tostring` as the game writes a date.
pub fn date_metatable(lua: &Lua) -> mlua::Result<Table> {
    if let Ok(table) = lua.named_registry_value::<Table>(DATE) {
        return Ok(table);
    }
    let key = |t: &Table| -> mlua::Result<(i64, i64, i64)> { Ok((t.raw_get("year")?, t.raw_get("month")?, t.raw_get("day")?)) };
    let meta = lua.create_table()?;
    meta.set("__lt", lua.create_function(move |_, (a, b): (Table, Table)| Ok(key(&a)? < key(&b)?))?)?;
    meta.set("__le", lua.create_function(move |_, (a, b): (Table, Table)| Ok(key(&a)? <= key(&b)?))?)?;
    meta.set("__eq", lua.create_function(move |_, (a, b): (Table, Table)| Ok(key(&a)? == key(&b)?))?)?;
    meta.set(
        "__tostring",
        lua.create_function(move |_, t: Table| {
            let (y, m, d) = key(&t)?;
            Ok(format!("{y}.{m}.{d}"))
        })?,
    )?;
    lua.set_named_registry_value(DATE, &meta)?;
    Ok(meta)
}

/// Extracts an exact 64-bit integer from a Lua integer or an integral Lua float
/// within the exact IEEE-754 representable `i64` range (`[-2^63, 2^63)`),
/// rejecting NaN, infinity, fractional floats, and out-of-range floats.
pub(crate) fn as_integer(value: &LuaValue) -> Option<i64> {
    const MIN_I64_F64: f64 = -9_223_372_036_854_775_808.0; // -2^63 (exact)
    const MAX_I64_EXCL_F64: f64 = 9_223_372_036_854_775_808.0; // +2^63 (exact)
    match value {
        LuaValue::Integer(i) => Some(*i),
        LuaValue::Number(n) if n.is_finite() && n.fract() == 0.0 && *n >= MIN_I64_F64 && *n < MAX_I64_EXCL_F64 => Some(*n as i64),
        _ => None,
    }
}

/// Failure when serializing a Rust value directly into Lua.
#[derive(Debug)]
pub enum SerializeError {
    /// A Lua runtime failure (such as hitting the sandbox memory limit).
    Lua(mlua::Error),
    /// A serialization failure reported by the value's `Serialize` impl.
    Custom(String),
}

impl fmt::Display for SerializeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Lua(e) => fmt::Display::fmt(e, f),
            Self::Custom(s) => f.write_str(s),
        }
    }
}

impl std::error::Error for SerializeError {}

impl From<mlua::Error> for SerializeError {
    fn from(error: mlua::Error) -> Self {
        Self::Lua(error)
    }
}

impl ser::Error for SerializeError {
    fn custom<T: fmt::Display>(msg: T) -> Self {
        Self::Custom(msg.to_string())
    }
}

/// Serializes `value` directly into a Lua value without constructing an
/// intermediate `serde_json::Value` tree. An object with exclusively integer
/// `year`, `month`, and `day` fields receives [`date_metatable`].
pub fn serialize_to_lua<T: Serialize + ?Sized>(lua: &Lua, value: &T) -> Result<LuaValue, SerializeError> {
    let date_meta = OnceCell::new();
    value.serialize(LuaSerializer { lua, date_meta: &date_meta })
}

#[derive(Clone, Copy)]
struct LuaSerializer<'lua, 'c> {
    lua: &'lua Lua,
    date_meta: &'c OnceCell<Table>,
}

impl<'lua, 'c> LuaSerializer<'lua, 'c> {
    fn date_metatable(&self) -> Result<Table, SerializeError> {
        if let Some(meta) = self.date_meta.get() {
            return Ok(meta.clone());
        }
        let meta = date_metatable(self.lua)?;
        let _ = self.date_meta.set(meta.clone());
        Ok(meta)
    }

    fn int_key_string(&self, value: impl fmt::Display) -> Result<LuaString, SerializeError> {
        Ok(self.lua.create_string(value.to_string())?)
    }
}

/// Tracks whether a table has exclusively integer `year`, `month`, and `day`
/// fields so it receives [`date_metatable`], matching [`to_lua`].
struct DateTracker {
    count: usize,
    /// Bits 0..=2 for integer `year`, `month`, `day`; bit 3 for any other field.
    mask: u8,
}

impl DateTracker {
    fn new() -> Self {
        Self { count: 0, mask: 0 }
    }

    fn record_bytes(&mut self, key: &[u8], value: &LuaValue) {
        self.count += 1;
        let bit = match (key, value) {
            (b"year", LuaValue::Integer(_)) => 1 << 0,
            (b"month", LuaValue::Integer(_)) => 1 << 1,
            (b"day", LuaValue::Integer(_)) => 1 << 2,
            _ => 1 << 3,
        };
        self.mask |= bit;
    }

    fn is_date(&self) -> bool {
        self.count == 3 && self.mask == 0b0111
    }
}

impl<'lua, 'c> Serializer for LuaSerializer<'lua, 'c> {
    type Ok = LuaValue;
    type Error = SerializeError;

    type SerializeSeq = LuaSeq<'lua, 'c>;
    type SerializeTuple = LuaSeq<'lua, 'c>;
    type SerializeTupleStruct = LuaSeq<'lua, 'c>;
    type SerializeTupleVariant = LuaTupleVariant<'lua, 'c>;
    type SerializeMap = LuaMap<'lua, 'c>;
    type SerializeStruct = LuaStruct<'lua, 'c>;
    type SerializeStructVariant = LuaStructVariant<'lua, 'c>;

    fn serialize_bool(self, v: bool) -> Result<LuaValue, SerializeError> {
        Ok(LuaValue::Boolean(v))
    }

    fn serialize_i8(self, v: i8) -> Result<LuaValue, SerializeError> {
        Ok(LuaValue::Integer(i64::from(v)))
    }

    fn serialize_i16(self, v: i16) -> Result<LuaValue, SerializeError> {
        Ok(LuaValue::Integer(i64::from(v)))
    }

    fn serialize_i32(self, v: i32) -> Result<LuaValue, SerializeError> {
        Ok(LuaValue::Integer(i64::from(v)))
    }

    fn serialize_i64(self, v: i64) -> Result<LuaValue, SerializeError> {
        Ok(LuaValue::Integer(v))
    }

    fn serialize_i128(self, v: i128) -> Result<LuaValue, SerializeError> {
        Ok(match i64::try_from(v) {
            Ok(i) => LuaValue::Integer(i),
            Err(_) => LuaValue::Number(v as f64),
        })
    }

    fn serialize_u8(self, v: u8) -> Result<LuaValue, SerializeError> {
        Ok(LuaValue::Integer(i64::from(v)))
    }

    fn serialize_u16(self, v: u16) -> Result<LuaValue, SerializeError> {
        Ok(LuaValue::Integer(i64::from(v)))
    }

    fn serialize_u32(self, v: u32) -> Result<LuaValue, SerializeError> {
        Ok(LuaValue::Integer(i64::from(v)))
    }

    fn serialize_u64(self, v: u64) -> Result<LuaValue, SerializeError> {
        Ok(match i64::try_from(v) {
            Ok(i) => LuaValue::Integer(i),
            Err(_) => LuaValue::Number(v as f64),
        })
    }

    fn serialize_u128(self, v: u128) -> Result<LuaValue, SerializeError> {
        Ok(match i64::try_from(v) {
            Ok(i) => LuaValue::Integer(i),
            Err(_) => LuaValue::Number(v as f64),
        })
    }

    fn serialize_f32(self, v: f32) -> Result<LuaValue, SerializeError> {
        self.serialize_f64(f64::from(v))
    }

    fn serialize_f64(self, v: f64) -> Result<LuaValue, SerializeError> {
        // Matches `serde_json::to_value`, which turns non-finite floats into `Value::Null`.
        Ok(if v.is_finite() { LuaValue::Number(v) } else { LuaValue::Nil })
    }

    fn serialize_char(self, v: char) -> Result<LuaValue, SerializeError> {
        let mut buf = [0u8; 4];
        Ok(LuaValue::String(self.lua.create_string(v.encode_utf8(&mut buf))?))
    }

    fn serialize_str(self, v: &str) -> Result<LuaValue, SerializeError> {
        Ok(LuaValue::String(self.lua.create_string(v)?))
    }

    fn serialize_bytes(self, v: &[u8]) -> Result<LuaValue, SerializeError> {
        let table = self.lua.create_table_with_capacity(v.len(), 0)?;
        for (i, &byte) in v.iter().enumerate() {
            table.raw_set(i + 1, i64::from(byte))?;
        }
        Ok(LuaValue::Table(table))
    }

    fn serialize_none(self) -> Result<LuaValue, SerializeError> {
        Ok(LuaValue::Nil)
    }

    fn serialize_some<T: Serialize + ?Sized>(self, value: &T) -> Result<LuaValue, SerializeError> {
        value.serialize(self)
    }

    fn serialize_unit(self) -> Result<LuaValue, SerializeError> {
        Ok(LuaValue::Nil)
    }

    fn serialize_unit_struct(self, _name: &'static str) -> Result<LuaValue, SerializeError> {
        Ok(LuaValue::Nil)
    }

    fn serialize_unit_variant(self, _name: &'static str, _variant_index: u32, variant: &'static str) -> Result<LuaValue, SerializeError> {
        self.serialize_str(variant)
    }

    fn serialize_newtype_struct<T: Serialize + ?Sized>(self, _name: &'static str, value: &T) -> Result<LuaValue, SerializeError> {
        value.serialize(self)
    }

    fn serialize_newtype_variant<T: Serialize + ?Sized>(
        self,
        _name: &'static str,
        _variant_index: u32,
        variant: &'static str,
        value: &T,
    ) -> Result<LuaValue, SerializeError> {
        let table = self.lua.create_table_with_capacity(0, 1)?;
        table.raw_set(variant, value.serialize(self)?)?;
        Ok(LuaValue::Table(table))
    }

    fn serialize_seq(self, len: Option<usize>) -> Result<Self::SerializeSeq, SerializeError> {
        let table = self.lua.create_table_with_capacity(len.unwrap_or(0), 0)?;
        Ok(LuaSeq { ser: self, table, next: 1 })
    }

    fn serialize_tuple(self, len: usize) -> Result<Self::SerializeTuple, SerializeError> {
        self.serialize_seq(Some(len))
    }

    fn serialize_tuple_struct(self, _name: &'static str, len: usize) -> Result<Self::SerializeTupleStruct, SerializeError> {
        self.serialize_seq(Some(len))
    }

    fn serialize_tuple_variant(
        self,
        _name: &'static str,
        _variant_index: u32,
        variant: &'static str,
        len: usize,
    ) -> Result<Self::SerializeTupleVariant, SerializeError> {
        Ok(LuaTupleVariant { variant, seq: self.serialize_seq(Some(len))? })
    }

    fn serialize_map(self, len: Option<usize>) -> Result<Self::SerializeMap, SerializeError> {
        let table = self.lua.create_table_with_capacity(0, len.unwrap_or(0))?;
        Ok(LuaMap { ser: self, table, key: None, date: DateTracker::new() })
    }

    fn serialize_struct(self, _name: &'static str, len: usize) -> Result<Self::SerializeStruct, SerializeError> {
        let table = self.lua.create_table_with_capacity(0, len)?;
        Ok(LuaStruct { ser: self, table, date: DateTracker::new() })
    }

    fn serialize_struct_variant(
        self,
        _name: &'static str,
        _variant_index: u32,
        variant: &'static str,
        len: usize,
    ) -> Result<Self::SerializeStructVariant, SerializeError> {
        Ok(LuaStructVariant { variant, inner: self.serialize_struct("", len)? })
    }

    fn collect_str<T: fmt::Display + ?Sized>(self, value: &T) -> Result<LuaValue, SerializeError> {
        Ok(LuaValue::String(self.lua.create_string(value.to_string())?))
    }
}

struct LuaSeq<'lua, 'c> {
    ser: LuaSerializer<'lua, 'c>,
    table: Table,
    next: usize,
}

impl SerializeSeq for LuaSeq<'_, '_> {
    type Ok = LuaValue;
    type Error = SerializeError;

    fn serialize_element<T: Serialize + ?Sized>(&mut self, value: &T) -> Result<(), SerializeError> {
        let v = value.serialize(self.ser)?;
        self.table.raw_set(self.next, v)?;
        self.next += 1;
        Ok(())
    }

    fn end(self) -> Result<LuaValue, SerializeError> {
        Ok(LuaValue::Table(self.table))
    }
}

impl SerializeTuple for LuaSeq<'_, '_> {
    type Ok = LuaValue;
    type Error = SerializeError;

    fn serialize_element<T: Serialize + ?Sized>(&mut self, value: &T) -> Result<(), SerializeError> {
        SerializeSeq::serialize_element(self, value)
    }

    fn end(self) -> Result<LuaValue, SerializeError> {
        SerializeSeq::end(self)
    }
}

impl SerializeTupleStruct for LuaSeq<'_, '_> {
    type Ok = LuaValue;
    type Error = SerializeError;

    fn serialize_field<T: Serialize + ?Sized>(&mut self, value: &T) -> Result<(), SerializeError> {
        SerializeSeq::serialize_element(self, value)
    }

    fn end(self) -> Result<LuaValue, SerializeError> {
        SerializeSeq::end(self)
    }
}

struct LuaTupleVariant<'lua, 'c> {
    variant: &'static str,
    seq: LuaSeq<'lua, 'c>,
}

impl SerializeTupleVariant for LuaTupleVariant<'_, '_> {
    type Ok = LuaValue;
    type Error = SerializeError;

    fn serialize_field<T: Serialize + ?Sized>(&mut self, value: &T) -> Result<(), SerializeError> {
        SerializeSeq::serialize_element(&mut self.seq, value)
    }

    fn end(self) -> Result<LuaValue, SerializeError> {
        let lua = self.seq.ser.lua;
        let items = SerializeSeq::end(self.seq)?;
        let outer = lua.create_table_with_capacity(0, 1)?;
        outer.raw_set(self.variant, items)?;
        Ok(LuaValue::Table(outer))
    }
}

struct LuaStruct<'lua, 'c> {
    ser: LuaSerializer<'lua, 'c>,
    table: Table,
    date: DateTracker,
}

impl SerializeStruct for LuaStruct<'_, '_> {
    type Ok = LuaValue;
    type Error = SerializeError;

    fn serialize_field<T: Serialize + ?Sized>(&mut self, key: &'static str, value: &T) -> Result<(), SerializeError> {
        let v = value.serialize(self.ser)?;
        self.date.record_bytes(key.as_bytes(), &v);
        self.table.raw_set(key, v)?;
        Ok(())
    }

    fn end(self) -> Result<LuaValue, SerializeError> {
        if self.date.is_date() {
            self.table.set_metatable(Some(self.ser.date_metatable()?))?;
        }
        Ok(LuaValue::Table(self.table))
    }
}

struct LuaStructVariant<'lua, 'c> {
    variant: &'static str,
    inner: LuaStruct<'lua, 'c>,
}

impl SerializeStructVariant for LuaStructVariant<'_, '_> {
    type Ok = LuaValue;
    type Error = SerializeError;

    fn serialize_field<T: Serialize + ?Sized>(&mut self, key: &'static str, value: &T) -> Result<(), SerializeError> {
        SerializeStruct::serialize_field(&mut self.inner, key, value)
    }

    fn end(self) -> Result<LuaValue, SerializeError> {
        let lua = self.inner.ser.lua;
        let fields = SerializeStruct::end(self.inner)?;
        let outer = lua.create_table_with_capacity(0, 1)?;
        outer.raw_set(self.variant, fields)?;
        Ok(LuaValue::Table(outer))
    }
}

struct LuaMap<'lua, 'c> {
    ser: LuaSerializer<'lua, 'c>,
    table: Table,
    key: Option<LuaString>,
    date: DateTracker,
}

impl SerializeMap for LuaMap<'_, '_> {
    type Ok = LuaValue;
    type Error = SerializeError;

    fn serialize_key<T: Serialize + ?Sized>(&mut self, key: &T) -> Result<(), SerializeError> {
        self.key = Some(key.serialize(MapKeySerializer(self.ser))?);
        Ok(())
    }

    fn serialize_value<T: Serialize + ?Sized>(&mut self, value: &T) -> Result<(), SerializeError> {
        let key = self.key.take().ok_or_else(|| SerializeError::Custom("serialize_value called before serialize_key".into()))?;
        let v = value.serialize(self.ser)?;
        self.date.record_bytes(&key.as_bytes(), &v);
        self.table.raw_set(key, v)?;
        Ok(())
    }

    fn serialize_entry<K: Serialize + ?Sized, V: Serialize + ?Sized>(&mut self, key: &K, value: &V) -> Result<(), SerializeError> {
        let key = key.serialize(MapKeySerializer(self.ser))?;
        let v = value.serialize(self.ser)?;
        self.date.record_bytes(&key.as_bytes(), &v);
        self.table.raw_set(key, v)?;
        Ok(())
    }

    fn end(self) -> Result<LuaValue, SerializeError> {
        if self.date.is_date() {
            self.table.set_metatable(Some(self.ser.date_metatable()?))?;
        }
        Ok(LuaValue::Table(self.table))
    }
}

/// Serializes map keys as Lua strings, matching `serde_json`'s key rules.
struct MapKeySerializer<'lua, 'c>(LuaSerializer<'lua, 'c>);

impl<'lua, 'c> MapKeySerializer<'lua, 'c> {
    fn non_string() -> SerializeError {
        SerializeError::Custom("key must be a string".into())
    }
}

impl<'lua, 'c> Serializer for MapKeySerializer<'lua, 'c> {
    type Ok = LuaString;
    type Error = SerializeError;

    type SerializeSeq = ser::Impossible<LuaString, SerializeError>;
    type SerializeTuple = ser::Impossible<LuaString, SerializeError>;
    type SerializeTupleStruct = ser::Impossible<LuaString, SerializeError>;
    type SerializeTupleVariant = ser::Impossible<LuaString, SerializeError>;
    type SerializeMap = ser::Impossible<LuaString, SerializeError>;
    type SerializeStruct = ser::Impossible<LuaString, SerializeError>;
    type SerializeStructVariant = ser::Impossible<LuaString, SerializeError>;

    fn serialize_bool(self, _v: bool) -> Result<LuaString, SerializeError> {
        Err(Self::non_string())
    }

    fn serialize_i8(self, v: i8) -> Result<LuaString, SerializeError> {
        self.0.int_key_string(v)
    }

    fn serialize_i16(self, v: i16) -> Result<LuaString, SerializeError> {
        self.0.int_key_string(v)
    }

    fn serialize_i32(self, v: i32) -> Result<LuaString, SerializeError> {
        self.0.int_key_string(v)
    }

    fn serialize_i64(self, v: i64) -> Result<LuaString, SerializeError> {
        self.0.int_key_string(v)
    }

    fn serialize_i128(self, v: i128) -> Result<LuaString, SerializeError> {
        self.0.int_key_string(v)
    }

    fn serialize_u8(self, v: u8) -> Result<LuaString, SerializeError> {
        self.0.int_key_string(v)
    }

    fn serialize_u16(self, v: u16) -> Result<LuaString, SerializeError> {
        self.0.int_key_string(v)
    }

    fn serialize_u32(self, v: u32) -> Result<LuaString, SerializeError> {
        self.0.int_key_string(v)
    }

    fn serialize_u64(self, v: u64) -> Result<LuaString, SerializeError> {
        self.0.int_key_string(v)
    }

    fn serialize_u128(self, v: u128) -> Result<LuaString, SerializeError> {
        self.0.int_key_string(v)
    }

    fn serialize_f32(self, _v: f32) -> Result<LuaString, SerializeError> {
        Err(Self::non_string())
    }

    fn serialize_f64(self, _v: f64) -> Result<LuaString, SerializeError> {
        Err(Self::non_string())
    }

    fn serialize_char(self, v: char) -> Result<LuaString, SerializeError> {
        let mut buf = [0u8; 4];
        Ok(self.0.lua.create_string(v.encode_utf8(&mut buf))?)
    }

    fn serialize_str(self, v: &str) -> Result<LuaString, SerializeError> {
        Ok(self.0.lua.create_string(v)?)
    }

    fn serialize_bytes(self, _v: &[u8]) -> Result<LuaString, SerializeError> {
        Err(Self::non_string())
    }

    fn serialize_none(self) -> Result<LuaString, SerializeError> {
        Err(Self::non_string())
    }

    fn serialize_some<T: Serialize + ?Sized>(self, value: &T) -> Result<LuaString, SerializeError> {
        value.serialize(self)
    }

    fn serialize_unit(self) -> Result<LuaString, SerializeError> {
        Err(Self::non_string())
    }

    fn serialize_unit_struct(self, _name: &'static str) -> Result<LuaString, SerializeError> {
        Err(Self::non_string())
    }

    fn serialize_unit_variant(self, _name: &'static str, _variant_index: u32, variant: &'static str) -> Result<LuaString, SerializeError> {
        Ok(self.0.lua.create_string(variant)?)
    }

    fn serialize_newtype_struct<T: Serialize + ?Sized>(self, _name: &'static str, value: &T) -> Result<LuaString, SerializeError> {
        value.serialize(self)
    }

    fn serialize_newtype_variant<T: Serialize + ?Sized>(
        self,
        _name: &'static str,
        _variant_index: u32,
        _variant: &'static str,
        _value: &T,
    ) -> Result<LuaString, SerializeError> {
        Err(Self::non_string())
    }

    fn serialize_seq(self, _len: Option<usize>) -> Result<Self::SerializeSeq, SerializeError> {
        Err(Self::non_string())
    }

    fn serialize_tuple(self, _len: usize) -> Result<Self::SerializeTuple, SerializeError> {
        Err(Self::non_string())
    }

    fn serialize_tuple_struct(self, _name: &'static str, _len: usize) -> Result<Self::SerializeTupleStruct, SerializeError> {
        Err(Self::non_string())
    }

    fn serialize_tuple_variant(
        self,
        _name: &'static str,
        _variant_index: u32,
        _variant: &'static str,
        _len: usize,
    ) -> Result<Self::SerializeTupleVariant, SerializeError> {
        Err(Self::non_string())
    }

    fn serialize_map(self, _len: Option<usize>) -> Result<Self::SerializeMap, SerializeError> {
        Err(Self::non_string())
    }

    fn serialize_struct(self, _name: &'static str, _len: usize) -> Result<Self::SerializeStruct, SerializeError> {
        Err(Self::non_string())
    }

    fn serialize_struct_variant(
        self,
        _name: &'static str,
        _variant_index: u32,
        _variant: &'static str,
        _len: usize,
    ) -> Result<Self::SerializeStructVariant, SerializeError> {
        Err(Self::non_string())
    }

    fn collect_str<T: fmt::Display + ?Sized>(self, value: &T) -> Result<LuaString, SerializeError> {
        Ok(self.0.lua.create_string(value.to_string())?)
    }
}

// ---------- direct Lua -> Rust deserialization ----------

/// How [`deserialize_from_lua`] interprets a Lua value for a capability argument.
#[derive(Clone, Copy, Debug)]
pub(crate) enum DeMode {
    /// Normal Lua value (numbers, strings, sequences, objects).
    Plain,
    /// Whole number: Lua integer or integral float (`n.fract() == 0.0`).
    Integer,
    /// `Kind::Army`: Lua integer / integral float formatted to decimal text, or string.
    Army,
    /// `Kind::Date`: `{ year, month, day }` table formatted as `"Y.M.D"`, or string.
    Date,
    /// Table must be a sequence (including empty `{}`); elements use `ElemMode`.
    Seq(ElemMode),
    /// `Kind::Allies`: string or sequence of strings.
    Allies,
}

#[derive(Clone, Copy, Debug)]
pub(crate) enum ElemMode {
    Plain,
    Integer,
    Army,
}

impl ElemMode {
    fn into_mode(self) -> DeMode {
        match self {
            Self::Plain => DeMode::Plain,
            Self::Integer => DeMode::Integer,
            Self::Army => DeMode::Army,
        }
    }
}

/// Failure when deserializing a Rust capability argument directly from Lua.
#[derive(Debug)]
pub(crate) struct DeError(pub(crate) String);

impl fmt::Display for DeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for DeError {}

impl de::Error for DeError {
    fn custom<T: fmt::Display>(msg: T) -> Self {
        Self(msg.to_string())
    }
}

impl From<mlua::Error> for DeError {
    fn from(error: mlua::Error) -> Self {
        Self(error.to_string())
    }
}

/// Deserializes `value` directly into `T` without constructing an intermediate
/// `serde_json::Value`.
pub(crate) fn deserialize_from_lua<T: DeserializeOwned>(value: &LuaValue, mode: DeMode) -> Result<T, DeError> {
    T::deserialize(LuaValueDe { value, mode, depth: 0 })
}

struct LuaValueDe<'a> {
    value: &'a LuaValue,
    mode: DeMode,
    depth: usize,
}

impl<'a> LuaValueDe<'a> {
    fn check_depth(&self) -> Result<(), DeError> {
        if self.depth > DEEPEST {
            return Err(DeError(format!("tables nested more than {DEEPEST} deep, or a table that holds itself")));
        }
        Ok(())
    }

    fn as_str(&self) -> Result<mlua::BorrowedStr<'a>, DeError> {
        match self.value {
            LuaValue::String(s) => s.to_str().map_err(|_| DeError("a string that is not UTF-8".into())),
            other => Err(DeError(format!("expected string, got {}", other.type_name()))),
        }
    }

    fn as_integer(&self) -> Result<i64, DeError> {
        as_integer(self.value).ok_or_else(|| DeError(format!("expected integer, got {}", self.value.type_name())))
    }

    fn visit_army_str<'de, V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, DeError> {
        if let Some(i) = as_integer(self.value) {
            let mut buf = [0u8; 32];
            let mut cursor = std::io::Cursor::new(&mut buf[..]);
            write!(cursor, "{i}").map_err(|e| DeError(e.to_string()))?;
            let len = cursor.position() as usize;
            let text = std::str::from_utf8(&buf[..len]).map_err(|e| DeError(e.to_string()))?;
            return visitor.visit_str(text);
        }
        match self.value {
            LuaValue::String(s) => {
                let text = s.to_str().map_err(|_| DeError("a string that is not UTF-8".into()))?;
                visitor.visit_str(&text)
            }
            other => Err(DeError(format!("expected army ID, got {}", other.type_name()))),
        }
    }

    fn visit_date_str<'de, V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, DeError> {
        match self.value {
            LuaValue::String(s) => {
                let text = s.to_str().map_err(|_| DeError("a string that is not UTF-8".into()))?;
                visitor.visit_str(&text)
            }
            LuaValue::Table(t) => {
                let (y, m, d): (i64, i64, i64) = (
                    t.raw_get("year").map_err(|_| DeError("date table has no integer year".into()))?,
                    t.raw_get("month").map_err(|_| DeError("date table has no integer month".into()))?,
                    t.raw_get("day").map_err(|_| DeError("date table has no integer day".into()))?,
                );
                let mut buf = [0u8; 64];
                let mut cursor = std::io::Cursor::new(&mut buf[..]);
                write!(cursor, "{y}.{m}.{d}").map_err(|e| DeError(e.to_string()))?;
                let len = cursor.position() as usize;
                let text = std::str::from_utf8(&buf[..len]).map_err(|e| DeError(e.to_string()))?;
                visitor.visit_str(text)
            }
            other => Err(DeError(format!("expected date, got {}", other.type_name()))),
        }
    }

    fn visit_checked_seq<'de, V: Visitor<'de>>(table: &Table, elem: ElemMode, depth: usize, visitor: V) -> Result<V::Value, DeError> {
        let len = table.raw_len();
        visitor.visit_seq(LuaSeqAccess { table, len, index: 1, elem, depth })
    }

    fn visit_table_seq<'de, V: Visitor<'de>>(table: &Table, elem: ElemMode, depth: usize, visitor: V) -> Result<V::Value, DeError> {
        let len = table.raw_len();
        let mut count = 0usize;
        for pair in table.pairs::<LuaValue, LuaValue>() {
            let (key, _) = pair?;
            count += 1;
            if !matches!(key, LuaValue::Integer(k) if k >= 1 && (k as usize) <= len) {
                return Err(DeError("a table whose integer keys are not a sequence from 1".into()));
            }
        }
        if count != len {
            return Err(DeError("a table whose integer keys are not a sequence from 1".into()));
        }
        visitor.visit_seq(LuaSeqAccess { table, len, index: 1, elem, depth })
    }

    fn visit_table_map<'de, V: Visitor<'de>>(table: &Table, depth: usize, visitor: V) -> Result<V::Value, DeError> {
        visitor.visit_map(LuaMapAccess { pairs: table.pairs::<LuaValue, LuaValue>(), pending: None, depth })
    }
}

impl<'de> Deserializer<'de> for LuaValueDe<'_> {
    type Error = DeError;

    fn deserialize_any<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, DeError> {
        self.check_depth()?;
        match self.mode {
            DeMode::Army => return self.visit_army_str(visitor),
            DeMode::Date => return self.visit_date_str(visitor),
            DeMode::Integer => return visitor.visit_i64(self.as_integer()?),
            DeMode::Seq(elem) => {
                let LuaValue::Table(table) = self.value else {
                    return Err(DeError(format!("expected list, got {}", self.value.type_name())));
                };
                return Self::visit_checked_seq(table, elem, self.depth, visitor);
            }
            DeMode::Allies => match self.value {
                LuaValue::String(s) => {
                    let text = s.to_str().map_err(|_| DeError("a string that is not UTF-8".into()))?;
                    return visitor.visit_str(&text);
                }
                LuaValue::Table(table) => return Self::visit_checked_seq(table, ElemMode::Plain, self.depth, visitor),
                other => return Err(DeError(format!("expected string or list, got {}", other.type_name()))),
            },
            DeMode::Plain => {}
        }
        match self.value {
            LuaValue::Nil => visitor.visit_unit(),
            LuaValue::Boolean(b) => visitor.visit_bool(*b),
            LuaValue::Integer(i) => visitor.visit_i64(*i),
            LuaValue::Number(n) if n.is_finite() => visitor.visit_f64(*n),
            LuaValue::Number(n) => Err(DeError(format!("{n} is not a number JSON can hold"))),
            LuaValue::String(s) => {
                let text = s.to_str().map_err(|_| DeError("a string that is not UTF-8".into()))?;
                visitor.visit_str(&text)
            }
            LuaValue::Table(table) => {
                let len = table.raw_len();
                let mut count = 0usize;
                let mut has_int = false;
                let mut has_str = false;
                let mut in_sequence = true;
                for pair in table.pairs::<LuaValue, LuaValue>() {
                    let (key, _) = pair?;
                    count += 1;
                    match key {
                        LuaValue::String(_) => has_str = true,
                        LuaValue::Integer(k) => {
                            has_int = true;
                            if k < 1 || (k as usize) > len {
                                in_sequence = false;
                            }
                        }
                        other => return Err(DeError(format!("a table with a {} key", other.type_name()))),
                    }
                }
                match (has_int, has_str) {
                    (false, _) => Self::visit_table_map(table, self.depth, visitor),
                    (true, false) if in_sequence && count == len => {
                        visitor.visit_seq(LuaSeqAccess { table, len, index: 1, elem: ElemMode::Plain, depth: self.depth })
                    }
                    (true, false) => Err(DeError("a table whose integer keys are not a sequence from 1".into())),
                    (true, true) => Err(DeError("a table with both string and integer keys".into())),
                }
            }
            other => Err(DeError(format!("a {} cannot be written", other.type_name()))),
        }
    }

    fn deserialize_bool<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, DeError> {
        match self.value {
            LuaValue::Boolean(b) => visitor.visit_bool(*b),
            other => Err(DeError(format!("expected boolean, got {}", other.type_name()))),
        }
    }

    fn deserialize_i8<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, DeError> {
        visitor.visit_i64(self.as_integer()?)
    }

    fn deserialize_i16<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, DeError> {
        visitor.visit_i64(self.as_integer()?)
    }

    fn deserialize_i32<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, DeError> {
        visitor.visit_i64(self.as_integer()?)
    }

    fn deserialize_i64<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, DeError> {
        visitor.visit_i64(self.as_integer()?)
    }

    fn deserialize_u8<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, DeError> {
        visitor.visit_i64(self.as_integer()?)
    }

    fn deserialize_u16<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, DeError> {
        visitor.visit_i64(self.as_integer()?)
    }

    fn deserialize_u32<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, DeError> {
        visitor.visit_i64(self.as_integer()?)
    }

    fn deserialize_u64<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, DeError> {
        let i = self.as_integer()?;
        if i >= 0 {
            visitor.visit_u64(i as u64)
        } else {
            visitor.visit_i64(i)
        }
    }

    fn deserialize_f32<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, DeError> {
        self.deserialize_f64(visitor)
    }

    fn deserialize_f64<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, DeError> {
        match self.value {
            LuaValue::Integer(i) => visitor.visit_i64(*i),
            LuaValue::Number(n) if n.is_finite() => visitor.visit_f64(*n),
            LuaValue::Number(n) => Err(DeError(format!("{n} is not a number JSON can hold"))),
            other => Err(DeError(format!("expected number, got {}", other.type_name()))),
        }
    }

    fn deserialize_char<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, DeError> {
        let s = self.as_str()?;
        visitor.visit_str(&s)
    }

    fn deserialize_str<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, DeError> {
        match self.mode {
            DeMode::Army => self.visit_army_str(visitor),
            DeMode::Date => self.visit_date_str(visitor),
            _ => {
                let s = self.as_str()?;
                visitor.visit_str(&s)
            }
        }
    }

    fn deserialize_string<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, DeError> {
        self.deserialize_str(visitor)
    }

    fn deserialize_bytes<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, DeError> {
        self.deserialize_seq(visitor)
    }

    fn deserialize_byte_buf<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, DeError> {
        self.deserialize_seq(visitor)
    }

    fn deserialize_option<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, DeError> {
        match self.value {
            LuaValue::Nil => visitor.visit_none(),
            _ => visitor.visit_some(self),
        }
    }

    fn deserialize_unit<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, DeError> {
        match self.value {
            LuaValue::Nil => visitor.visit_unit(),
            other => Err(DeError(format!("expected nil, got {}", other.type_name()))),
        }
    }

    fn deserialize_unit_struct<V: Visitor<'de>>(self, _name: &'static str, visitor: V) -> Result<V::Value, DeError> {
        self.deserialize_unit(visitor)
    }

    fn deserialize_newtype_struct<V: Visitor<'de>>(self, _name: &'static str, visitor: V) -> Result<V::Value, DeError> {
        visitor.visit_newtype_struct(self)
    }

    fn deserialize_seq<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, DeError> {
        self.check_depth()?;
        let LuaValue::Table(table) = self.value else {
            return Err(DeError(format!("expected list, got {}", self.value.type_name())));
        };
        match self.mode {
            DeMode::Seq(elem) => Self::visit_checked_seq(table, elem, self.depth, visitor),
            DeMode::Allies => Self::visit_checked_seq(table, ElemMode::Plain, self.depth, visitor),
            _ => Self::visit_table_seq(table, ElemMode::Plain, self.depth, visitor),
        }
    }

    fn deserialize_tuple<V: Visitor<'de>>(self, _len: usize, visitor: V) -> Result<V::Value, DeError> {
        self.deserialize_seq(visitor)
    }

    fn deserialize_tuple_struct<V: Visitor<'de>>(self, _name: &'static str, _len: usize, visitor: V) -> Result<V::Value, DeError> {
        self.deserialize_seq(visitor)
    }

    fn deserialize_map<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, DeError> {
        self.check_depth()?;
        let LuaValue::Table(table) = self.value else {
            return Err(DeError(format!("expected table, got {}", self.value.type_name())));
        };
        Self::visit_table_map(table, self.depth, visitor)
    }

    fn deserialize_struct<V: Visitor<'de>>(self, _name: &'static str, _fields: &'static [&'static str], visitor: V) -> Result<V::Value, DeError> {
        self.deserialize_map(visitor)
    }

    fn deserialize_enum<V: Visitor<'de>>(self, _name: &'static str, _variants: &'static [&'static str], visitor: V) -> Result<V::Value, DeError> {
        self.check_depth()?;
        match self.value {
            LuaValue::String(s) => {
                let text = s.to_str().map_err(|_| DeError("a string that is not UTF-8".into()))?;
                visitor.visit_enum(IntoDeserializer::<DeError>::into_deserializer(text.as_ref()))
            }
            LuaValue::Table(table) => {
                let mut found: Option<(LuaString, LuaValue)> = None;
                for pair in table.pairs::<LuaValue, LuaValue>() {
                    let (k, v) = pair?;
                    let LuaValue::String(s) = k else {
                        return Err(DeError(format!("a table with a {} key", k.type_name())));
                    };
                    if found.is_some() {
                        return Err(DeError("expected a table with a single variant key".into()));
                    }
                    found = Some((s, v));
                }
                let Some((variant, payload)) = found else {
                    return Err(DeError("expected a table with a variant key, got empty table".into()));
                };
                visitor.visit_enum(LuaEnumAccess { variant, payload, depth: self.depth + 1 })
            }
            other => Err(DeError(format!("expected string or table, got {}", other.type_name()))),
        }
    }

    fn deserialize_identifier<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, DeError> {
        self.deserialize_str(visitor)
    }

    fn deserialize_ignored_any<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, DeError> {
        self.deserialize_any(visitor)
    }
}

struct LuaSeqAccess<'a> {
    table: &'a Table,
    len: usize,
    index: usize,
    elem: ElemMode,
    depth: usize,
}

impl<'de> SeqAccess<'de> for LuaSeqAccess<'_> {
    type Error = DeError;

    fn next_element_seed<T: de::DeserializeSeed<'de>>(&mut self, seed: T) -> Result<Option<T::Value>, DeError> {
        if self.index > self.len {
            return Ok(None);
        }
        let item: LuaValue = self.table.raw_get(self.index)?;
        self.index += 1;
        seed.deserialize(LuaValueDe { value: &item, mode: self.elem.into_mode(), depth: self.depth + 1 }).map(Some)
    }

    fn size_hint(&self) -> Option<usize> {
        Some(self.len.saturating_sub(self.index - 1))
    }
}

struct LuaMapAccess<'a> {
    pairs: mlua::TablePairs<'a, LuaValue, LuaValue>,
    pending: Option<LuaValue>,
    depth: usize,
}

impl<'de> MapAccess<'de> for LuaMapAccess<'_> {
    type Error = DeError;

    fn next_key_seed<K: de::DeserializeSeed<'de>>(&mut self, seed: K) -> Result<Option<K::Value>, DeError> {
        let Some(pair) = self.pairs.next() else {
            return Ok(None);
        };
        let (key, value) = pair?;
        match key {
            LuaValue::String(s) => {
                let text = s.to_str().map_err(|_| DeError("a key that is not UTF-8".into()))?;
                self.pending = Some(value);
                seed.deserialize(IntoDeserializer::<DeError>::into_deserializer(text.as_ref())).map(Some)
            }
            LuaValue::Integer(_) => Err(DeError("a table with integer keys where an object was expected".into())),
            other => Err(DeError(format!("a table with a {} key", other.type_name()))),
        }
    }

    fn next_value_seed<V: de::DeserializeSeed<'de>>(&mut self, seed: V) -> Result<V::Value, DeError> {
        let value = self.pending.take().ok_or_else(|| DeError("next_value_seed called before next_key_seed".into()))?;
        seed.deserialize(LuaValueDe { value: &value, mode: DeMode::Plain, depth: self.depth + 1 })
    }
}

struct LuaEnumAccess {
    variant: LuaString,
    payload: LuaValue,
    depth: usize,
}

impl<'de> EnumAccess<'de> for LuaEnumAccess {
    type Error = DeError;
    type Variant = LuaVariantAccess;

    fn variant_seed<V: de::DeserializeSeed<'de>>(self, seed: V) -> Result<(V::Value, Self::Variant), DeError> {
        let text = self.variant.to_str().map_err(|_| DeError("a key that is not UTF-8".into()))?;
        let variant = seed.deserialize(IntoDeserializer::<DeError>::into_deserializer(text.as_ref()))?;
        Ok((variant, LuaVariantAccess { payload: self.payload, depth: self.depth }))
    }
}

struct LuaVariantAccess {
    payload: LuaValue,
    depth: usize,
}

impl<'de> VariantAccess<'de> for LuaVariantAccess {
    type Error = DeError;

    fn unit_variant(self) -> Result<(), DeError> {
        match self.payload {
            LuaValue::Nil => Ok(()),
            other => Err(DeError(format!("expected unit variant, got {}", other.type_name()))),
        }
    }

    fn newtype_variant_seed<T: de::DeserializeSeed<'de>>(self, seed: T) -> Result<T::Value, DeError> {
        seed.deserialize(LuaValueDe { value: &self.payload, mode: DeMode::Plain, depth: self.depth })
    }

    fn tuple_variant<V: Visitor<'de>>(self, _len: usize, visitor: V) -> Result<V::Value, DeError> {
        LuaValueDe { value: &self.payload, mode: DeMode::Plain, depth: self.depth }.deserialize_seq(visitor)
    }

    fn struct_variant<V: Visitor<'de>>(self, _fields: &'static [&'static str], visitor: V) -> Result<V::Value, DeError> {
        LuaValueDe { value: &self.payload, mode: DeMode::Plain, depth: self.depth }.deserialize_map(visitor)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn eval(lua: &Lua, code: &str) -> LuaValue {
        lua.load(code).eval().unwrap()
    }

    #[test]
    fn tables_are_objects_or_arrays_and_integers_stay_whole() {
        let lua = Lua::new();
        let value = eval(&lua, "return { name = 'x', ids = { 545460846646, 4611686018427387905 }, half = 0.5, empty = {} }");
        assert_eq!(to_json(&value).unwrap(), json!({"name": "x", "ids": [545460846646i64, 4611686018427387905i64], "half": 0.5, "empty": {}}));
        let back = to_lua(&lua, &to_json(&value).unwrap()).unwrap();
        assert_eq!(to_json(&back).unwrap(), to_json(&value).unwrap());
    }

    #[test]
    fn what_json_cannot_hold_is_refused_with_why() {
        let lua = Lua::new();
        for (code, says) in [
            ("return { f = print }", "function"),
            ("return { 1, 2, x = 3 }", "both string and integer"),
            ("return { [1] = 1, [3] = 3 }", "not a sequence"),
            ("local t = {} t.t = t return t", "holds itself"),
            ("return { [true] = 1 }", "boolean key"),
        ] {
            let error = to_json(&eval(&lua, code)).unwrap_err();
            assert!(error.contains(says), "{code}: {error}");
        }
    }

    #[test]
    fn a_date_compares_and_prints_as_the_game_writes_it() {
        let lua = Lua::new();
        lua.globals().set("a", to_lua(&lua, &json!({"year": 1444, "month": 11, "day": 11})).unwrap()).unwrap();
        lua.globals().set("b", to_lua(&lua, &json!({"year": 1444, "month": 2, "day": 1})).unwrap()).unwrap();
        lua.globals().set("c", to_lua(&lua, &json!({"year": 1444, "month": 11, "day": 11})).unwrap()).unwrap();
        let checks: (bool, bool, bool, String) = lua.load("return b < a, a == c, a <= c, tostring(a)").eval().unwrap();
        assert_eq!(checks, (true, true, true, "1444.11.11".to_string()));
    }

    #[test]
    fn direct_serialization_matches_json_roundtrip_and_attaches_date_metatable() {
        use eu4_harmony_remote::{
            armies::{Army, ArmyAnswer, ArmyKind, Units},
            form,
            provinces::{Province, ProvinceAnswer, ProvinceKind},
            script::{FlagState, ScriptAnswer},
            session::{Session, SessionAnswer},
            Answer, ArmyId, CountryTag, Date, ProvinceId,
        };
        let lua = Lua::new();
        let answers = vec![
            Answer::Session(SessionAnswer::Get(Session {
                number: 7,
                player: Some(CountryTag(*b"MNG")),
                observing: false,
                date: Date::from_ymd(1444, 11, 11).unwrap(),
            })),
            Answer::Province(ProvinceAnswer::List(vec![
                Province {
                    id: ProvinceId(1816),
                    kind: ProvinceKind::Land,
                    visible: true,
                    owner: Some(CountryTag(*b"MNG")),
                    controller: Some(CountryTag(*b"MNG")),
                },
                Province { id: ProvinceId(1817), kind: ProvinceKind::Sea, visible: false, owner: None, controller: None },
            ])),
            Answer::Army(ArmyAnswer::Get(Army {
                id: ArmyId(4_294_967_377),
                owner: CountryTag(*b"TUR"),
                kind: ArmyKind::Army,
                province: Some(ProvinceId(149)),
                regiments: 12,
                in_battle: false,
                sieging: true,
                assaulting: false,
                retreating: false,
                exiled: true,
                movement_locked: false,
                attached_to: None,
                mission: Some(eu4_harmony_remote::armies::UnitMission::Drill),
                mothballed: false,
                blocked: Vec::new(),
                route: vec![ProvinceId(150), ProvinceId(151)],
                route_by: None,
                aboard: None,
                carrying: 0,
                units: Units { infantry: 10, cavalry: 2, ..Default::default() },
                strength: 12.0,
                max_strength: 12.0,
                morale: 3.5,
                max_morale: 3.5,
                leader: None,
                maintenance: Some(6.0),
            })),
            Answer::Script(ScriptAnswer::Flag(FlagState { set: true, day: Some(Date::from_ymd(1444, 11, 11).unwrap()) })),
            Answer::Script(ScriptAnswer::SetFlag(())),
        ];
        for answer in &answers {
            let direct = form::as_lua(|| serialize_to_lua(&lua, answer)).unwrap();
            let via_json = to_lua(&lua, &form::as_lua(|| serde_json::to_value(answer).unwrap())).unwrap();
            assert_eq!(to_json(&direct).unwrap(), to_json(&via_json).unwrap());
        }
        // Date values serialized directly receive the shared date metatable.
        let session = Answer::Session(SessionAnswer::Get(Session {
            number: 1,
            player: Some(CountryTag(*b"MNG")),
            observing: false,
            date: Date::from_ymd(1444, 11, 11).unwrap(),
        }));
        let earlier = Date::from_ymd(1444, 2, 1).unwrap();
        lua.globals().set("s", form::as_lua(|| serialize_to_lua(&lua, &session)).unwrap()).unwrap();
        lua.globals().set("d0", form::as_lua(|| serialize_to_lua(&lua, &earlier)).unwrap()).unwrap();
        let checks: (bool, String) = lua.load("return d0 < s.date, tostring(s.date)").eval().unwrap();
        assert_eq!(checks, (true, "1444.11.11".to_string()));
    }

    #[test]
    fn direct_serialization_handles_flatten_non_finite_and_large_u64() {
        #[derive(serde::Serialize)]
        struct Inner {
            nested_date: eu4_harmony_remote::Date,
            tag: eu4_harmony_remote::CountryTag,
        }
        #[derive(serde::Serialize)]
        struct Flattened {
            #[serde(flatten)]
            inner: Inner,
            nan_val: f64,
            big_u64: u64,
        }
        let lua = Lua::new();
        let sample = Flattened {
            inner: Inner { nested_date: eu4_harmony_remote::Date::from_ymd(1500, 1, 1).unwrap(), tag: eu4_harmony_remote::CountryTag(*b"FRA") },
            nan_val: f64::NAN,
            big_u64: u64::MAX,
        };
        let direct = eu4_harmony_remote::form::as_lua(|| serialize_to_lua(&lua, &sample)).unwrap();
        let via_json = to_lua(&lua, &eu4_harmony_remote::form::as_lua(|| serde_json::to_value(&sample).unwrap())).unwrap();
        assert_eq!(to_json(&direct).unwrap(), to_json(&via_json).unwrap());
        lua.globals().set("f", direct).unwrap();
        let printed: String = lua.load("return tostring(f.nested_date)").eval().unwrap();
        assert_eq!(printed, "1500.1.1");
    }

    #[test]
    fn direct_serialization_edge_cases_and_direct_deserialization_cycle_guard() {
        use std::collections::BTreeMap;

        // 3-field struct with float/None values must NOT receive date_metatable.
        #[derive(serde::Serialize)]
        struct NotADate {
            year: f64,
            month: Option<i32>,
            day: i32,
        }
        #[derive(serde::Serialize)]
        enum Variants {
            Tuple(i32, &'static str),
            Struct { a: i32, when: eu4_harmony_remote::Date },
            Newtype(i32),
        }
        let lua = Lua::new();
        let not_date = serialize_to_lua(&lua, &NotADate { year: 1444.5, month: None, day: 11 }).unwrap();
        lua.globals().set("nd", not_date).unwrap();
        let has_mt: bool = lua.load("return getmetatable(nd) ~= nil").eval().unwrap();
        assert!(!has_mt);

        for variant in
            [Variants::Tuple(1, "two"), Variants::Struct { a: 7, when: eu4_harmony_remote::Date::from_ymd(1444, 11, 11).unwrap() }, Variants::Newtype(42)]
        {
            let direct = eu4_harmony_remote::form::as_lua(|| serialize_to_lua(&lua, &variant)).unwrap();
            let via_json = to_lua(&lua, &eu4_harmony_remote::form::as_lua(|| serde_json::to_value(&variant).unwrap())).unwrap();
            assert_eq!(to_json(&direct).unwrap(), to_json(&via_json).unwrap());
        }

        // Integer map keys serialize to string keys, matching serde_json; bool keys fail with Custom.
        let mut int_map = BTreeMap::new();
        int_map.insert(151u32, "Constantinople");
        let map_lua = serialize_to_lua(&lua, &int_map).unwrap();
        assert_eq!(to_json(&map_lua).unwrap(), json!({"151": "Constantinople"}));
        let mut bad_map = BTreeMap::new();
        bad_map.insert(true, 1);
        assert!(matches!(serialize_to_lua(&lua, &bad_map), Err(SerializeError::Custom(_))));

        // Self-referential table hits DEEPEST in direct deserialization too.
        let cyclic = eval(&lua, "local t = {} t.t = t return t");
        let err = deserialize_from_lua::<serde_json::Value>(&cyclic, DeMode::Plain).unwrap_err();
        assert!(err.0.contains("holds itself"), "{}", err.0);

        // Sparse zero-keyed table is rejected by both to_json and deserialize_from_lua.
        let sparse = eval(&lua, "return { [0] = 1, [2] = 2 }");
        assert!(to_json(&sparse).unwrap_err().contains("not a sequence"));
        assert!(deserialize_from_lua::<Vec<i64>>(&sparse, DeMode::Plain).unwrap_err().0.contains("not a sequence"));
    }
}
