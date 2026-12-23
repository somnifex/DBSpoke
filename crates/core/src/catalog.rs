use std::path::Path;

use serde::Serialize;

use crate::{Profile, Result, sqlite};

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ObjectIndex {
    pub name: String,
    pub unique: bool,
    pub primary_key: bool,
}

pub fn sqlite_indexes(profile: &Profile, table: &str) -> Result<Vec<ObjectIndex>> {
    let db = sqlite::open_database(Path::new(&profile.path), true, true)?;
    let mut query = db.prepare(
        "SELECT name, [unique], origin = 'pk' FROM pragma_index_list(?, 'main') ORDER BY name",
    )?;
    Ok(query
        .query_map([table], |row| {
            Ok(ObjectIndex {
                name: row.get(0)?,
                unique: row.get(1)?,
                primary_key: row.get(2)?,
            })
        })?
        .collect::<rusqlite::Result<_>>()?)
}
