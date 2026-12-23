use std::sync::Arc;

use sqlx_core::sql_str::SqlStr;
pub(crate) use sqlx_core::statement::Statement;
use sqlx_core::{Either, HashMap};

use crate::column::ColumnIndex;
use crate::error::Error;
use crate::ext::ustr::UStr;
use crate::{Dameng, DmArguments, DmColumn, DmTypeInfo};

#[derive(Debug, Clone)]
pub struct DmStatement {
    pub(crate) sql: SqlStr,
    pub(crate) metadata: Arc<DmStatementMetadata>,
}

#[derive(Debug, Default)]
pub(crate) struct DmStatementMetadata {
    pub(crate) columns: Vec<DmColumn>,
    pub(crate) column_names: Arc<HashMap<UStr, usize>>,
    pub(crate) parameters: usize,
}

impl Statement for DmStatement {
    type Database = Dameng;

    fn into_sql(self) -> SqlStr {
        self.sql
    }

    fn sql(&self) -> &SqlStr {
        &self.sql
    }

    fn parameters(&self) -> Option<Either<&[DmTypeInfo], usize>> {
        Some(Either::Right(self.metadata.parameters))
    }

    fn columns(&self) -> &[DmColumn] {
        &self.metadata.columns
    }

    impl_statement_query!(DmArguments);
}

impl ColumnIndex<DmStatement> for &'_ str {
    fn index(&self, statement: &DmStatement) -> Result<usize, Error> {
        statement
            .metadata
            .column_names
            .get(*self)
            .ok_or_else(|| Error::ColumnNotFound((*self).into()))
            .copied()
    }
}
