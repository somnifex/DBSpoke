use crate::arguments::DmArguments;
use crate::connection::DmConnection;
use crate::query_result::DmQueryResult;
use crate::statement::DmStatement;
use crate::transaction::DmTransactionManager;
use crate::value::{DmValue, DmValueRef};
use crate::{DmColumn, DmRow, DmTypeInfo};

pub(crate) use sqlx_core::database::{Database, HasStatementCache};

/// Dameng database driver.
#[derive(Debug)]
pub struct Dameng;

impl Database for Dameng {
    type Connection = DmConnection;
    type TransactionManager = DmTransactionManager;
    type Row = DmRow;
    type QueryResult = DmQueryResult;
    type Column = DmColumn;
    type TypeInfo = DmTypeInfo;
    type Value = DmValue;
    type ValueRef<'r> = DmValueRef<'r>;
    type Arguments = DmArguments;
    type ArgumentBuffer = Vec<u8>;
    type Statement = DmStatement;

    const NAME: &'static str = "Dameng";
    const URL_SCHEMES: &'static [&'static str] = &["dm", "dameng"];
}

impl HasStatementCache for Dameng {}
