// Copyright 2023 the Xilem Authors
// SPDX-License-Identifier: Apache-2.0

type CowStr = std::borrow::Cow<'static, str>;

/// Representation of an attribute value.
///
/// This type is used as optimization, to avoid allocations, as it's copied around a lot
#[derive(PartialEq, Clone, Debug, PartialOrd)]
pub enum AttributeValue {
    /// Present boolean attribute, serialized as the empty string.
    True,
    /// Signed 16-bit integer.
    I16(i16),
    /// Unsigned 16-bit integer.
    U16(u16),
    /// Signed 32-bit integer.
    I32(i32),
    /// Unsigned 32-bit integer.
    U32(u32),
    /// Unsigned pointer-sized integer.
    Usize(usize),
    /// Single-precision floating-point value.
    F32(f32),
    /// Double-precision floating-point value.
    F64(f64),
    /// Owned or borrowed text.
    String(CowStr),
}

impl AttributeValue {
    #[must_use = "Use the serialized attribute value."]
    /// Convert to the DOM attribute string; a present boolean attribute serializes to an empty string.
    pub fn serialize(&self) -> std::borrow::Cow<'_, str> {
        match self {
            Self::True => "".into(), // empty string is equivalent to a true set attribute
            Self::I16(n) => n.to_string().into(),
            Self::U16(n) => n.to_string().into(),
            Self::I32(n) => n.to_string().into(),
            Self::U32(n) => n.to_string().into(),
            Self::Usize(n) => n.to_string().into(),
            Self::F32(n) => n.to_string().into(),
            Self::F64(n) => n.to_string().into(),
            Self::String(s) => std::borrow::Cow::Borrowed(s),
        }
    }
}

/// Types implementing this trait can be used as value in e.g. [`Element::attr`](`crate::interfaces::Element::attr`)
pub trait IntoAttributeValue: Sized {
    /// Convert to a present attribute value, or return `None` to remove the attribute.
    fn into_attr_value(self) -> Option<AttributeValue>;
}

impl<T: IntoAttributeValue> IntoAttributeValue for Option<T> {
    fn into_attr_value(self) -> Option<AttributeValue> {
        self.and_then(T::into_attr_value)
    }
}

impl IntoAttributeValue for bool {
    fn into_attr_value(self) -> Option<AttributeValue> {
        self.then_some(AttributeValue::True)
    }
}

impl IntoAttributeValue for AttributeValue {
    fn into_attr_value(self) -> Option<AttributeValue> {
        Some(self)
    }
}

impl IntoAttributeValue for i16 {
    fn into_attr_value(self) -> Option<AttributeValue> {
        Some(AttributeValue::I16(self))
    }
}

impl IntoAttributeValue for u16 {
    fn into_attr_value(self) -> Option<AttributeValue> {
        Some(AttributeValue::U16(self))
    }
}

impl IntoAttributeValue for i32 {
    fn into_attr_value(self) -> Option<AttributeValue> {
        Some(AttributeValue::I32(self))
    }
}

impl IntoAttributeValue for u32 {
    fn into_attr_value(self) -> Option<AttributeValue> {
        Some(AttributeValue::U32(self))
    }
}

impl IntoAttributeValue for usize {
    fn into_attr_value(self) -> Option<AttributeValue> {
        Some(AttributeValue::Usize(self))
    }
}

impl IntoAttributeValue for f32 {
    fn into_attr_value(self) -> Option<AttributeValue> {
        Some(AttributeValue::F32(self))
    }
}

impl IntoAttributeValue for f64 {
    fn into_attr_value(self) -> Option<AttributeValue> {
        Some(AttributeValue::F64(self))
    }
}

impl IntoAttributeValue for String {
    fn into_attr_value(self) -> Option<AttributeValue> {
        Some(AttributeValue::String(self.into()))
    }
}

impl IntoAttributeValue for CowStr {
    fn into_attr_value(self) -> Option<AttributeValue> {
        Some(AttributeValue::String(self))
    }
}

impl IntoAttributeValue for &'static str {
    fn into_attr_value(self) -> Option<AttributeValue> {
        Some(AttributeValue::String(self.into()))
    }
}
