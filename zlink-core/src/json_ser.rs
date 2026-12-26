//! A JSON serializer, adapted from the one of serde_json.
//!
//! Unlike that one, it works without `std`, appends to a `Vec` up to a maximum length, and fails
//! for floats that are NaN or infinite, which serde_json writes as `null`.

use alloc::vec::Vec;
use core::{
    fmt::{self, Display},
    mem,
};
use serde::ser::{self, Serialize};

/// Append the given data structure to `buf` as JSON, with a null terminator.
///
/// Fails rather than have `buf` grow over `max_len` bytes. Whatever it fails for, it leaves `buf`
/// as it was.
pub(crate) fn append_message<T>(value: &T, buf: &mut Vec<u8>, max_len: usize) -> Result<()>
where
    T: ?Sized + Serialize,
{
    let len = buf.len();
    let mut ser = Serializer {
        output: buf,
        max_len,
    };
    let mut result = value.serialize(&mut ser).and_then(|()| ser.write(b"\0"));
    if buf.len() > max_len {
        // It had the capacity already, and the serializer only checks what it has `buf` grow to.
        result = Err(Error::BufferOverflow);
    }
    if result.is_err() {
        buf.truncate(len);
    }

    result
}

/// Errors that can occur during serialization.
///
/// Every serialization step returns this type, so keep it small. A `serde_json::Error` stores its
/// details behind a pointer.
#[derive(Debug)]
pub enum Error {
    /// Key must be a string.
    KeyMustBeAString,
    /// The serialized value doesn't fit the maximum length of the buffer.
    BufferOverflow,
    /// A float is NaN or infinite, which JSON can't represent, and the Varlink specification
    /// forbids sending.
    NonFiniteFloat,
    /// The value failed to serialize itself, with this error of its own.
    Custom(serde_json::Error),
}

impl Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::KeyMustBeAString => write!(f, "key must be a string"),
            Error::BufferOverflow => write!(f, "buffer overflow"),
            Error::NonFiniteFloat => write!(f, "NaN and infinite floats can't be sent"),
            Error::Custom(e) => e.fmt(f),
        }
    }
}

impl ser::Error for Error {
    fn custom<T: Display>(msg: T) -> Self {
        Error::Custom(ser::Error::custom(msg))
    }
}

impl core::error::Error for Error {}

impl From<Error> for crate::Error {
    fn from(e: Error) -> Self {
        match e {
            Error::BufferOverflow => crate::Error::BufferOverflow,
            // The error of the public API is serde_json's.
            Error::Custom(e) => crate::Error::Json(e),
            e => crate::Error::Json(ser::Error::custom(e)),
        }
    }
}

/// Result type for serialization operations.
pub(crate) type Result<T> = core::result::Result<T, Error>;

/// A serializer that appends the JSON to `output`.
///
/// It checks `max_len` only when `output` has to grow, which keeps the other writes cheap, and
/// [`append_message`] checks the final length.
struct Serializer<'a> {
    output: &'a mut Vec<u8>,
    max_len: usize,
}

impl Serializer<'_> {
    #[inline]
    fn write(&mut self, bytes: &[u8]) -> Result<()> {
        if bytes.len() > self.output.capacity() - self.output.len() {
            return self.grow_and_write(bytes);
        }
        self.output.extend_from_slice(bytes);

        Ok(())
    }

    /// Writes `bytes`, which there is no room for yet.
    #[cold]
    fn grow_and_write(&mut self, bytes: &[u8]) -> Result<()> {
        let len = self.output.len();
        let new_len = len + bytes.len();
        if new_len > self.max_len {
            return Err(Error::BufferOverflow);
        }
        let capacity = (self.output.capacity() * 2).clamp(new_len, self.max_len);
        self.output.reserve_exact(capacity - len);
        self.output.extend_from_slice(bytes);

        Ok(())
    }

    /// Writes `s` as a JSON string.
    fn write_string(&mut self, s: &str) -> Result<()> {
        self.write(b"\"")?;
        let mut rest = s.as_bytes();
        while let Some(i) = first_escaped(rest) {
            self.write(&rest[..i])?;
            match rest[i] {
                b'"' => self.write(b"\\\"")?,
                b'\\' => self.write(b"\\\\")?,
                b'\n' => self.write(b"\\n")?,
                b'\r' => self.write(b"\\r")?,
                b'\t' => self.write(b"\\t")?,
                0x08 => self.write(b"\\b")?,
                0x0c => self.write(b"\\f")?,
                b => {
                    let digit = |n: u8| b"0123456789abcdef"[usize::from(n)];
                    self.write(&[b'\\', b'u', b'0', b'0', digit(b >> 4), digit(b & 0xf)])?;
                }
            }
            rest = &rest[i + 1..];
        }
        self.write(rest)?;
        self.write(b"\"")
    }

    /// Writes the start of a variant that has data, up to that data.
    fn begin_variant(&mut self, variant: &str) -> Result<()> {
        self.write(b"{")?;
        self.write_string(variant)?;
        self.write(b":")
    }
}

/// The index of the first of `bytes` that has to be escaped in a JSON string.
fn first_escaped(bytes: &[u8]) -> Option<usize> {
    const CHUNK_LEN: usize = 16;
    let has_escaped =
        |chunk: &[u8; CHUNK_LEN]| chunk.iter().fold(false, |any, b| any | is_escaped(*b));

    // Most strings have no such byte, which takes much less to tell from whole chunks than from one
    // byte after the other.
    let (chunks, _) = bytes.as_chunks();
    let num_clean = chunks
        .iter()
        .take_while(|chunk| !has_escaped(chunk))
        .count();
    let start = num_clean * CHUNK_LEN;
    let i = bytes[start..]
        .iter()
        .position(|b| IS_ESCAPED[usize::from(*b)])?;

    Some(start + i)
}

/// Whether each byte has to be escaped in a JSON string.
static IS_ESCAPED: [bool; 256] = {
    let mut escaped = [false; 256];
    let mut b = 0;
    while b < escaped.len() {
        escaped[b] = is_escaped(b as u8);
        b += 1;
    }

    escaped
};

/// Whether `b` has to be escaped in a JSON string.
const fn is_escaped(b: u8) -> bool {
    // Without branches, so that the compiler can check many bytes at once.
    (b < b' ') | (b == b'"') | (b == b'\\')
}

/// Defines the methods of a serializer that serialize the integers of the given types.
macro_rules! serialize_integers {
    ($($method:ident: $ty:ty,)*) => {
        $(
            #[inline]
            fn $method(self, value: $ty) -> Result<()> {
                self.write(itoa::Buffer::new().format(value).as_bytes())
            }
        )*
    };
}

/// Defines the methods of a serializer that serialize the floats of the given types.
macro_rules! serialize_floats {
    ($($method:ident: $ty:ty,)*) => {
        $(
            #[inline]
            fn $method(self, value: $ty) -> Result<()> {
                if !value.is_finite() {
                    return Err(Error::NonFiniteFloat);
                }

                self.write(ryu::Buffer::new().format_finite(value).as_bytes())
            }
        )*
    };
}

impl<'a, 'b> ser::Serializer for &'a mut Serializer<'b> {
    type Ok = ();
    type Error = Error;

    type SerializeSeq = Compound<'a, 'b>;
    type SerializeTuple = Compound<'a, 'b>;
    type SerializeTupleStruct = Compound<'a, 'b>;
    type SerializeTupleVariant = Compound<'a, 'b>;
    type SerializeMap = Compound<'a, 'b>;
    type SerializeStruct = Compound<'a, 'b>;
    type SerializeStructVariant = Compound<'a, 'b>;

    #[inline]
    fn serialize_bool(self, value: bool) -> Result<()> {
        self.write(if value { b"true" } else { b"false" })
    }

    serialize_integers! {
        serialize_i8: i8,
        serialize_i16: i16,
        serialize_i32: i32,
        serialize_i64: i64,
        serialize_i128: i128,
        serialize_u8: u8,
        serialize_u16: u16,
        serialize_u32: u32,
        serialize_u64: u64,
        serialize_u128: u128,
    }

    // Unlike serde_json, which writes `null` for them, a non-finite float fails to be serialized,
    // even in a field that can be `null`: it's for the interface to map such floats to `null`, or
    // to some other value.
    serialize_floats! {
        serialize_f32: f32,
        serialize_f64: f64,
    }

    #[inline]
    fn serialize_char(self, value: char) -> Result<()> {
        // A char encoded as UTF-8 takes 4 bytes at most.
        self.write_string(value.encode_utf8(&mut [0; 4]))
    }

    #[inline]
    fn serialize_str(self, value: &str) -> Result<()> {
        self.write_string(value)
    }

    #[inline]
    fn serialize_bytes(self, value: &[u8]) -> Result<()> {
        self.collect_seq(value)
    }

    #[inline]
    fn serialize_none(self) -> Result<()> {
        self.serialize_unit()
    }

    #[inline]
    fn serialize_some<T>(self, value: &T) -> Result<()>
    where
        T: ?Sized + Serialize,
    {
        value.serialize(self)
    }

    #[inline]
    fn serialize_unit(self) -> Result<()> {
        self.write(b"null")
    }

    #[inline]
    fn serialize_unit_struct(self, _name: &'static str) -> Result<()> {
        self.serialize_unit()
    }

    #[inline]
    fn serialize_unit_variant(
        self,
        _name: &'static str,
        _variant_index: u32,
        variant: &'static str,
    ) -> Result<()> {
        self.write_string(variant)
    }

    #[inline]
    fn serialize_newtype_struct<T>(self, _name: &'static str, value: &T) -> Result<()>
    where
        T: ?Sized + Serialize,
    {
        value.serialize(self)
    }

    #[inline]
    fn serialize_newtype_variant<T>(
        self,
        _name: &'static str,
        _variant_index: u32,
        variant: &'static str,
        value: &T,
    ) -> Result<()>
    where
        T: ?Sized + Serialize,
    {
        self.begin_variant(variant)?;
        value.serialize(&mut *self)?;
        self.write(b"}")
    }

    #[inline]
    fn serialize_seq(self, _len: Option<usize>) -> Result<Self::SerializeSeq> {
        self.write(b"[")?;

        Ok(Compound {
            ser: self,
            first: true,
        })
    }

    #[inline]
    fn serialize_tuple(self, len: usize) -> Result<Self::SerializeTuple> {
        self.serialize_seq(Some(len))
    }

    #[inline]
    fn serialize_tuple_struct(
        self,
        _name: &'static str,
        len: usize,
    ) -> Result<Self::SerializeTupleStruct> {
        self.serialize_seq(Some(len))
    }

    #[inline]
    fn serialize_tuple_variant(
        self,
        _name: &'static str,
        _variant_index: u32,
        variant: &'static str,
        len: usize,
    ) -> Result<Self::SerializeTupleVariant> {
        self.begin_variant(variant)?;
        self.serialize_seq(Some(len))
    }

    #[inline]
    fn serialize_map(self, _len: Option<usize>) -> Result<Self::SerializeMap> {
        self.write(b"{")?;

        Ok(Compound {
            ser: self,
            first: true,
        })
    }

    #[inline]
    fn serialize_struct(self, _name: &'static str, len: usize) -> Result<Self::SerializeStruct> {
        self.serialize_map(Some(len))
    }

    #[inline]
    fn serialize_struct_variant(
        self,
        _name: &'static str,
        _variant_index: u32,
        variant: &'static str,
        len: usize,
    ) -> Result<Self::SerializeStructVariant> {
        self.begin_variant(variant)?;
        self.serialize_map(Some(len))
    }
}

/// An array or an object that is being serialized.
struct Compound<'a, 'b> {
    ser: &'a mut Serializer<'b>,
    /// Whether nothing in it was serialized yet.
    first: bool,
}

impl Compound<'_, '_> {
    #[inline]
    fn element<T>(&mut self, value: &T) -> Result<()>
    where
        T: ?Sized + Serialize,
    {
        self.separate()?;
        value.serialize(&mut *self.ser)
    }

    #[inline]
    fn field<T>(&mut self, key: &str, value: &T) -> Result<()>
    where
        T: ?Sized + Serialize,
    {
        self.separate()?;
        self.ser.write_string(key)?;
        self.ser.write(b":")?;
        value.serialize(&mut *self.ser)
    }

    /// Writes the comma that goes before everything in it but the first.
    #[inline]
    fn separate(&mut self) -> Result<()> {
        if mem::replace(&mut self.first, false) {
            return Ok(());
        }

        self.ser.write(b",")
    }
}

impl ser::SerializeSeq for Compound<'_, '_> {
    type Ok = ();
    type Error = Error;

    #[inline]
    fn serialize_element<T>(&mut self, value: &T) -> Result<()>
    where
        T: ?Sized + Serialize,
    {
        self.element(value)
    }

    #[inline]
    fn end(self) -> Result<()> {
        self.ser.write(b"]")
    }
}

impl ser::SerializeTuple for Compound<'_, '_> {
    type Ok = ();
    type Error = Error;

    #[inline]
    fn serialize_element<T>(&mut self, value: &T) -> Result<()>
    where
        T: ?Sized + Serialize,
    {
        self.element(value)
    }

    #[inline]
    fn end(self) -> Result<()> {
        self.ser.write(b"]")
    }
}

impl ser::SerializeTupleStruct for Compound<'_, '_> {
    type Ok = ();
    type Error = Error;

    #[inline]
    fn serialize_field<T>(&mut self, value: &T) -> Result<()>
    where
        T: ?Sized + Serialize,
    {
        self.element(value)
    }

    #[inline]
    fn end(self) -> Result<()> {
        self.ser.write(b"]")
    }
}

impl ser::SerializeTupleVariant for Compound<'_, '_> {
    type Ok = ();
    type Error = Error;

    #[inline]
    fn serialize_field<T>(&mut self, value: &T) -> Result<()>
    where
        T: ?Sized + Serialize,
    {
        self.element(value)
    }

    #[inline]
    fn end(self) -> Result<()> {
        self.ser.write(b"]}")
    }
}

impl ser::SerializeMap for Compound<'_, '_> {
    type Ok = ();
    type Error = Error;

    #[inline]
    fn serialize_key<T>(&mut self, key: &T) -> Result<()>
    where
        T: ?Sized + Serialize,
    {
        self.separate()?;
        let start = self.ser.output.len();
        key.serialize(&mut *self.ser)?;
        let key = &self.ser.output[start..];
        if key.starts_with(b"\"") {
            return Ok(());
        }

        // Integers can be keys as well, in quotes.
        if !key.iter().all(|b| matches!(b, b'-' | b'0'..=b'9')) {
            return Err(Error::KeyMustBeAString);
        }
        let end = self.ser.output.len();
        self.ser.write(b"\"\"")?;
        self.ser.output.copy_within(start..end, start + 1);
        self.ser.output[start] = b'"';

        Ok(())
    }

    #[inline]
    fn serialize_value<T>(&mut self, value: &T) -> Result<()>
    where
        T: ?Sized + Serialize,
    {
        self.ser.write(b":")?;
        value.serialize(&mut *self.ser)
    }

    #[inline]
    fn end(self) -> Result<()> {
        self.ser.write(b"}")
    }
}

impl ser::SerializeStruct for Compound<'_, '_> {
    type Ok = ();
    type Error = Error;

    #[inline]
    fn serialize_field<T>(&mut self, key: &'static str, value: &T) -> Result<()>
    where
        T: ?Sized + Serialize,
    {
        self.field(key, value)
    }

    #[inline]
    fn end(self) -> Result<()> {
        self.ser.write(b"}")
    }
}

impl ser::SerializeStructVariant for Compound<'_, '_> {
    type Ok = ();
    type Error = Error;

    #[inline]
    fn serialize_field<T>(&mut self, key: &'static str, value: &T) -> Result<()>
    where
        T: ?Sized + Serialize,
    {
        self.field(key, value)
    }

    #[inline]
    fn end(self) -> Result<()> {
        self.ser.write(b"}}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::{collections::BTreeMap, string::String, vec};
    use core::ffi::CStr;
    use serde::Serialize;

    #[test]
    fn test_serialize_primitives() {
        assert_eq!(to_json(&true), "true");
        assert_eq!(to_json(&false), "false");
        assert_eq!(to_json(&42i32), "42");
        assert_eq!(to_json(&-42i64), "-42");
        assert_eq!(to_json(&2.5f64), "2.5");
        assert_eq!(to_json(&"hello"), "\"hello\"");
    }

    #[test]
    fn test_serialize_struct() {
        #[derive(Serialize)]
        struct Test {
            name: &'static str,
            value: i32,
        }

        let test = Test {
            name: "test",
            value: 42,
        };
        assert_eq!(to_json(&test), r#"{"name":"test","value":42}"#);
    }

    #[test]
    fn test_serialize_array() {
        assert_eq!(to_json(&[1, 2, 3, 4, 5]), "[1,2,3,4,5]");
    }

    #[test]
    fn non_finite_floats() {
        let mut buf = Vec::new();
        for value in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            let result = append_message(&value, &mut buf, 128);
            assert!(matches!(result, Err(Error::NonFiniteFloat)), "{result:?}");
        }
        for value in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            let result = append_message(&value, &mut buf, 128);
            assert!(matches!(result, Err(Error::NonFiniteFloat)), "{result:?}");
        }
        let result = append_message(&Some(f64::NAN), &mut buf, 128);
        assert!(matches!(result, Err(Error::NonFiniteFloat)), "{result:?}");
    }

    #[test]
    fn test_serialize_escape() {
        assert_eq!(to_json(&"hello\n\"world\""), r#""hello\n\"world\"""#);
    }

    #[test]
    fn serialize_escapes_at_any_index() {
        for len in 0..36 {
            for i in 0..len {
                for j in i..len {
                    let mut s = vec![b'x'; len];
                    s[i] = b'\n';
                    s[j] = b'"';
                    let s = String::from_utf8(s).unwrap();
                    assert_eq!(to_json(&s), serde_json::to_string(&s).unwrap());
                }
            }
        }
    }

    /// The JSON is that of serde_json, for all kinds of values.
    #[test]
    fn serialize_as_serde_json_does() {
        #[derive(Serialize)]
        struct Unit;
        #[derive(Serialize)]
        struct Newtype(char);
        #[derive(Serialize)]
        struct Tuple(i128, u128);
        #[derive(Serialize)]
        struct Struct<'a> {
            bytes: &'a CStr,
            #[serde(skip_serializing_if = "Option::is_none")]
            skipped: Option<u8>,
            some: Option<(f32, f64)>,
            none: Option<()>,
        }
        #[derive(Serialize, PartialEq, Eq, PartialOrd, Ord)]
        enum Enum {
            Unit,
            Newtype(u32),
            Tuple(bool, i8),
            Struct { a: u16, b: i64 },
        }

        let structs = (Unit, Newtype('ä'), Tuple(i128::MIN, u128::MAX), ());
        let object = Struct {
            bytes: c"bytes",
            skipped: None,
            some: Some((f32::MIN_POSITIVE, -1e-300)),
            none: None,
        };
        let variants = [
            Enum::Unit,
            Enum::Newtype(u32::MAX),
            Enum::Tuple(true, i8::MIN),
            Enum::Struct { a: 1, b: i64::MIN },
        ];
        let ascii: String = (0..=0x7f).map(char::from).collect();
        let strings = [
            "",
            "\"",
            "x\\",
            "\u{1f}日本",
            "\u{7f} is a control character too",
            &ascii,
        ];
        let keys = (
            BTreeMap::from([("\"a\"", 1), ("b", 2)]),
            BTreeMap::from([('\n', 1), ('c', 2)]),
            BTreeMap::from([(-1, vec![1]), (20, vec![])]),
            BTreeMap::from([(u64::MAX, ())]),
            BTreeMap::from([(Enum::Unit, ())]),
        );
        let empty = (BTreeMap::<u8, u8>::new(), [0u8; 0], Vec::<u8>::new());

        let value = (structs, object, variants, strings, keys, empty);
        assert_eq!(to_json(&value), serde_json::to_string(&value).unwrap());
    }

    #[test]
    fn serialize_keys_that_are_not_strings() {
        #[derive(Serialize, PartialEq, Eq, PartialOrd, Ord)]
        enum Key {
            Newtype(u8),
        }

        fn check<K>(key: K)
        where
            K: Serialize + Ord,
        {
            let result = append_message(&BTreeMap::from([(key, 1)]), &mut Vec::new(), 128);
            assert!(matches!(result, Err(Error::KeyMustBeAString)), "{result:?}");
        }

        check(true);
        check(());
        check(None::<u8>);
        check([1, 2]);
        check(Key::Newtype(1));
        check(BTreeMap::from([("a", 1)]));
    }

    #[test]
    fn serialize_optional_keys() {
        let map = BTreeMap::from([(Some("a"), 1), (Some("b"), 2)]);
        assert_eq!(to_json(&map), r#"{"a":1,"b":2}"#);
        assert_eq!(to_json(&BTreeMap::from([(Some(1), 2)])), r#"{"1":2}"#);
    }

    #[test]
    fn serialize_up_to_a_length() {
        // A buffer that has to grow for each message, and one that has the capacity for all of
        // them.
        for capacity in [3, 64] {
            let mut buf = Vec::with_capacity(capacity);
            buf.extend_from_slice(b"[]\0");
            append_message(&[12, 34], &mut buf, 11).unwrap();
            assert_eq!(buf, b"[]\0[12,34]\0");

            // Neither a message nor its terminator can get the buffer over the length.
            for (message, max_len) in [("", 11), ("", 13), ("abcdef", 15)] {
                let result = append_message(&message, &mut buf, max_len);
                assert!(matches!(result, Err(Error::BufferOverflow)), "{result:?}");
                assert_eq!(buf, b"[]\0[12,34]\0");
            }
            append_message(&"", &mut buf, 14).unwrap();
            assert_eq!(buf, b"[]\0[12,34]\0\"\"\0");
        }
    }

    fn to_json<T>(value: &T) -> String
    where
        T: Serialize,
    {
        let mut buf = Vec::new();
        append_message(value, &mut buf, 4096).unwrap();
        assert_eq!(buf.pop(), Some(b'\0'));

        String::from_utf8(buf).unwrap()
    }
}
