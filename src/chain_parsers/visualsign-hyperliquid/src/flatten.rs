#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::fmt;

use serde::ser::{self, Impossible, Serialize};

use crate::address::SERDE_NAME as ADDRESS;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Leaf {
    pub path: String,
    pub data_type: &'static str,
    pub value: String,
}

#[derive(Debug, Default)]
pub struct Flat {
    pub leaves: Vec<Leaf>,
    pub keys: Vec<String>,
}

pub fn flatten<T: Serialize + ?Sized>(value: &T) -> Result<Flat, String> {
    let mut flat = Flat::default();
    value
        .serialize(Flattener {
            flat: &mut flat,
            path: String::new(),
            address: false,
        })
        .map_err(|e| e.0)?;
    Ok(flat)
}

#[derive(Debug)]
pub struct Error(String);

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Error {}

impl ser::Error for Error {
    fn custom<T: fmt::Display>(msg: T) -> Self {
        Self(msg.to_string())
    }
}

fn join(path: &str, segment: &str) -> String {
    if path.is_empty() {
        segment.to_string()
    } else {
        format!("{path}.{segment}")
    }
}

struct Flattener<'a> {
    flat: &'a mut Flat,
    path: String,
    address: bool,
}

impl<'a> Flattener<'a> {
    fn leaf(self, data_type: &'static str, value: String) -> Result<(), Error> {
        self.flat.leaves.push(Leaf {
            path: self.path,
            data_type,
            value,
        });
        Ok(())
    }

    fn child(&mut self, segment: &str) -> Flattener<'_> {
        Flattener {
            flat: self.flat,
            path: join(&self.path, segment),
            address: false,
        }
    }

    fn compound(self) -> Compound<'a> {
        Compound {
            flat: self.flat,
            path: self.path,
            index: 0,
            marker: None,
        }
    }

    fn list(self) -> Compound<'a> {
        let marker = self.flat.leaves.len();
        self.flat.leaves.push(Leaf {
            path: self.path.clone(),
            data_type: "list",
            value: String::new(),
        });
        Compound {
            marker: Some(marker),
            ..self.compound()
        }
    }

    fn refuse(&self, what: &str) -> Error {
        Error(format!(
            "{what} at {:?} has no intermediate representation",
            self.path
        ))
    }
}

impl<'a> ser::Serializer for Flattener<'a> {
    type Ok = ();
    type Error = Error;
    type SerializeSeq = Compound<'a>;
    type SerializeTuple = Compound<'a>;
    type SerializeTupleStruct = Compound<'a>;
    type SerializeTupleVariant = Impossible<(), Error>;
    type SerializeMap = Impossible<(), Error>;
    type SerializeStruct = Compound<'a>;
    type SerializeStructVariant = Impossible<(), Error>;

    fn serialize_bool(self, v: bool) -> Result<(), Error> {
        self.leaf("bool", v.to_string())
    }

    fn serialize_i8(self, v: i8) -> Result<(), Error> {
        self.serialize_i64(v.into())
    }

    fn serialize_i16(self, v: i16) -> Result<(), Error> {
        self.serialize_i64(v.into())
    }

    fn serialize_i32(self, v: i32) -> Result<(), Error> {
        self.serialize_i64(v.into())
    }

    fn serialize_i64(self, v: i64) -> Result<(), Error> {
        self.leaf("int64", v.to_string())
    }

    fn serialize_u8(self, v: u8) -> Result<(), Error> {
        self.serialize_u64(v.into())
    }

    fn serialize_u16(self, v: u16) -> Result<(), Error> {
        self.serialize_u64(v.into())
    }

    fn serialize_u32(self, v: u32) -> Result<(), Error> {
        self.serialize_u64(v.into())
    }

    fn serialize_u64(self, v: u64) -> Result<(), Error> {
        self.leaf("uint64", v.to_string())
    }

    fn serialize_f32(self, _: f32) -> Result<(), Error> {
        Err(self.refuse("a float"))
    }

    fn serialize_f64(self, _: f64) -> Result<(), Error> {
        Err(self.refuse("a float"))
    }

    fn serialize_char(self, v: char) -> Result<(), Error> {
        self.leaf("string", v.to_string())
    }

    fn serialize_str(self, v: &str) -> Result<(), Error> {
        let data_type = if self.address { "address" } else { "string" };
        self.leaf(data_type, v.to_string())
    }

    fn serialize_bytes(self, _: &[u8]) -> Result<(), Error> {
        Err(self.refuse("a byte string"))
    }

    fn serialize_none(self) -> Result<(), Error> {
        self.leaf("null", String::new())
    }

    fn serialize_some<T: Serialize + ?Sized>(self, value: &T) -> Result<(), Error> {
        value.serialize(self)
    }

    fn serialize_unit(self) -> Result<(), Error> {
        self.leaf("null", String::new())
    }

    fn serialize_unit_struct(self, _: &'static str) -> Result<(), Error> {
        self.serialize_unit()
    }

    fn serialize_unit_variant(
        self,
        _: &'static str,
        _: u32,
        variant: &'static str,
    ) -> Result<(), Error> {
        self.leaf("string", variant.to_string())
    }

    fn serialize_newtype_struct<T: Serialize + ?Sized>(
        self,
        name: &'static str,
        value: &T,
    ) -> Result<(), Error> {
        value.serialize(Flattener {
            address: name == ADDRESS,
            ..self
        })
    }

    fn serialize_newtype_variant<T: Serialize + ?Sized>(
        mut self,
        _: &'static str,
        _: u32,
        variant: &'static str,
        value: &T,
    ) -> Result<(), Error> {
        let key = join(&self.path, variant);
        self.flat.keys.push(key);
        value.serialize(self.child(variant))
    }

    fn serialize_seq(self, _: Option<usize>) -> Result<Compound<'a>, Error> {
        Ok(self.list())
    }

    fn serialize_tuple(self, _: usize) -> Result<Compound<'a>, Error> {
        Ok(self.list())
    }

    fn serialize_tuple_struct(self, _: &'static str, _: usize) -> Result<Compound<'a>, Error> {
        Ok(self.list())
    }

    fn serialize_tuple_variant(
        self,
        _: &'static str,
        _: u32,
        _: &'static str,
        _: usize,
    ) -> Result<Impossible<(), Error>, Error> {
        Err(self.refuse("a tuple variant"))
    }

    fn serialize_map(self, _: Option<usize>) -> Result<Impossible<(), Error>, Error> {
        Err(self.refuse("a map"))
    }

    fn serialize_struct(self, _: &'static str, _: usize) -> Result<Compound<'a>, Error> {
        Ok(self.compound())
    }

    fn serialize_struct_variant(
        self,
        _: &'static str,
        _: u32,
        _: &'static str,
        _: usize,
    ) -> Result<Impossible<(), Error>, Error> {
        Err(self.refuse("a struct variant"))
    }
}

struct Compound<'a> {
    flat: &'a mut Flat,
    path: String,
    index: usize,
    marker: Option<usize>,
}

impl Compound<'_> {
    fn element<T: Serialize + ?Sized>(&mut self, value: &T) -> Result<(), Error> {
        let segment = self.index.to_string();
        self.index += 1;
        self.member(&segment, value)
    }

    fn close(self) -> Result<(), Error> {
        if let Some(i) = self.marker
            && let Some(leaf) = self.flat.leaves.get_mut(i)
        {
            leaf.value = self.index.to_string();
        }
        Ok(())
    }

    fn member<T: Serialize + ?Sized>(&mut self, segment: &str, value: &T) -> Result<(), Error> {
        let path = join(&self.path, segment);
        self.flat.keys.push(path.clone());
        value.serialize(Flattener {
            flat: self.flat,
            path,
            address: false,
        })
    }
}

impl ser::SerializeSeq for Compound<'_> {
    type Ok = ();
    type Error = Error;

    fn serialize_element<T: Serialize + ?Sized>(&mut self, value: &T) -> Result<(), Error> {
        self.element(value)
    }

    fn end(self) -> Result<(), Error> {
        self.close()
    }
}

impl ser::SerializeTuple for Compound<'_> {
    type Ok = ();
    type Error = Error;

    fn serialize_element<T: Serialize + ?Sized>(&mut self, value: &T) -> Result<(), Error> {
        self.element(value)
    }

    fn end(self) -> Result<(), Error> {
        self.close()
    }
}

impl ser::SerializeTupleStruct for Compound<'_> {
    type Ok = ();
    type Error = Error;

    fn serialize_field<T: Serialize + ?Sized>(&mut self, value: &T) -> Result<(), Error> {
        self.element(value)
    }

    fn end(self) -> Result<(), Error> {
        self.close()
    }
}

impl ser::SerializeStruct for Compound<'_> {
    type Ok = ();
    type Error = Error;

    fn serialize_field<T: Serialize + ?Sized>(
        &mut self,
        key: &'static str,
        value: &T,
    ) -> Result<(), Error> {
        self.member(key, value)
    }

    fn end(self) -> Result<(), Error> {
        Ok(())
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    #[test]
    fn a_float_is_refused() {
        let err = flatten(&vec![1.5_f64]).unwrap_err();
        assert!(err.contains("a float at \"0\""), "{err}");
    }

    #[test]
    fn a_byte_string_is_refused() {
        struct Raw;
        impl Serialize for Raw {
            fn serialize<S: ser::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
                s.serialize_bytes(b"ab")
            }
        }
        let err = flatten(&Raw).unwrap_err();
        assert!(err.contains("a byte string"), "{err}");
    }

    #[test]
    fn a_map_is_refused() {
        let map: std::collections::BTreeMap<&str, u64> = [("a", 1)].into();
        let err = flatten(&map).unwrap_err();
        assert!(err.contains("a map"), "{err}");
    }

    #[test]
    fn a_list_records_its_length_before_its_elements() {
        let value: (Vec<u64>, Vec<u64>) = (vec![7], Vec::new());
        let flat = flatten(&value).unwrap();
        let leaves: Vec<(&str, &str, &str)> = flat
            .leaves
            .iter()
            .map(|l| (l.path.as_str(), l.data_type, l.value.as_str()))
            .collect();
        assert_eq!(
            leaves,
            [
                ("", "list", "2"),
                ("0", "list", "1"),
                ("0.0", "uint64", "7"),
                ("1", "list", "0"),
            ]
        );
    }
}
