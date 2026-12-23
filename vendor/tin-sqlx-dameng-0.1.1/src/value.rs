use std::borrow::Cow;
use std::str::from_utf8;

use bytes::Bytes;
use sqlx_core::error::{BoxDynError, UnexpectedNullError};
pub(crate) use sqlx_core::value::{Value, ValueRef};

use crate::{Dameng, DmTypeInfo};

/// Owned Dameng value.
#[derive(Clone)]
pub struct DmValue {
    pub(crate) value: Option<Bytes>,
    pub(crate) type_info: DmTypeInfo,
}

/// Borrowed Dameng value.
#[derive(Clone)]
pub struct DmValueRef<'r> {
    pub(crate) value: Option<&'r [u8]>,
    pub(crate) type_info: DmTypeInfo,
}

impl DmValueRef<'_> {
    pub(crate) fn as_bytes(&self) -> Result<&[u8], BoxDynError> {
        match self.value {
            Some(v) => Ok(v),
            None => Err(UnexpectedNullError.into()),
        }
    }

    pub(crate) fn as_str(&self) -> Result<&str, BoxDynError> {
        Ok(from_utf8(self.as_bytes()?)?)
    }
}

impl Value for DmValue {
    type Database = Dameng;

    fn as_ref(&self) -> DmValueRef<'_> {
        DmValueRef {
            value: self.value.as_deref(),
            type_info: self.type_info.clone(),
        }
    }

    fn type_info(&self) -> Cow<'_, DmTypeInfo> {
        Cow::Borrowed(&self.type_info)
    }

    fn is_null(&self) -> bool {
        self.value.is_none()
    }
}

impl<'r> ValueRef<'r> for DmValueRef<'r> {
    type Database = Dameng;

    fn to_owned(&self) -> DmValue {
        DmValue {
            value: self.value.map(Bytes::copy_from_slice),
            type_info: self.type_info.clone(),
        }
    }

    fn type_info(&self) -> Cow<'_, DmTypeInfo> {
        Cow::Borrowed(&self.type_info)
    }

    fn is_null(&self) -> bool {
        self.value.is_none()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn owned_roundtrip_via_ref() {
        let owned = DmValue {
            value: Some(Bytes::from_static(b"abc")),
            type_info: DmTypeInfo::varchar(),
        };
        assert!(!Value::is_null(&owned));
        let borrowed = owned.as_ref();
        assert_eq!(borrowed.as_str().unwrap(), "abc");
        let again = ValueRef::to_owned(&borrowed);
        assert_eq!(again.as_ref().as_bytes().unwrap(), b"abc");
    }

    #[test]
    fn null_owned() {
        let owned = DmValue {
            value: None,
            type_info: DmTypeInfo::null(),
        };
        assert!(Value::is_null(&owned));
        assert!(ValueRef::is_null(&owned.as_ref()));
    }
}
