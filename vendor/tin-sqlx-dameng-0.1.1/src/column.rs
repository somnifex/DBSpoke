use crate::{Dameng, DmTypeInfo};

pub(crate) use sqlx_core::column::{Column, ColumnIndex, ColumnOrigin};

/// A column of a result row.
#[derive(Debug, Clone)]
pub struct DmColumn {
    pub(crate) ordinal: usize,
    pub(crate) name: String,
    pub(crate) type_info: DmTypeInfo,
}

impl Column for DmColumn {
    type Database = Dameng;

    fn ordinal(&self) -> usize {
        self.ordinal
    }

    fn name(&self) -> &str {
        &self.name
    }

    fn type_info(&self) -> &DmTypeInfo {
        &self.type_info
    }

    fn origin(&self) -> ColumnOrigin {
        ColumnOrigin::Unknown
    }
}
