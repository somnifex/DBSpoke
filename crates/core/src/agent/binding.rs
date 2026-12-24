//! 仅在对象操作时展开动态范围。初次发现按 Key、目标代次、对象锁定字段。
use super::{Grant, ObjectGrant, Session, agent_database, denied, duck_file, grid};
use crate::Result;
use rusqlite::{OptionalExtension, params};
use std::path::Path;

pub(super) struct Dynamic {
    pub epoch: i64,
    pub query: bool,
    pub future: bool,
    pub terms: Vec<String>,
    pub file: duck_file::Identity,
}
fn sensitive(name: &str, terms: &[String]) -> bool {
    let name = name.to_lowercase();
    let compact = name.replace(['_', '-', ' '], "");
    [
        "password",
        "passwd",
        "pwd",
        "token",
        "secret",
        "apikey",
        "privatekey",
        "idcard",
        "passport",
        "bankcard",
        "cardnumber",
        "creditcard",
        "mobile",
        "phone",
        "ssn",
        "密码",
        "口令",
        "密钥",
        "令牌",
        "身份证",
        "护照",
        "银行卡",
        "手机号",
        "电话号码",
    ]
    .iter()
    .any(|term| compact.contains(term))
        || terms
            .iter()
            .any(|term| !term.is_empty() && name.contains(&term.to_lowercase()))
}
impl Session {
    pub(super) async fn expand(&self, grant: &mut Grant) -> Result<Option<duck_file::CheckedFile>> {
        let Some(dynamic) = &grant.dynamic else {
            return Ok(None);
        };
        let profile = self.profile(grant, &grant.connection)?;
        let path = Path::new(&profile.path);
        let file = duck_file::CheckedFile::open(path)?;
        if file.identity != dynamic.file {
            return Err(denied());
        }
        let tables = if let Some(identity) = grant.duck_file {
            super::duck_catalog(&profile, move |p| crate::duck::dynamic_tables(p, identity)).await?
        } else {
            let mut db = agent_database(&profile, None)?;
            let snapshot = db.transaction()?;
            let names=snapshot.prepare("SELECT name FROM pragma_table_list WHERE schema='main' AND type='table' AND name NOT GLOB 'sqlite_*' ORDER BY name")?.query_map([],|r|r.get::<_,String>(0))?.collect::<rusqlite::Result<Vec<_>>>()?;
            let mut tables = Vec::new();
            for name in names {
                let (columns, kind) = grid::schema(&snapshot, &name)?;
                tables.push((
                    crate::SchemaObject {
                        name,
                        kind,
                        schema: None,
                    },
                    columns,
                ));
            }
            tables
        };
        file.verify_identity(path)?;
        let mut workspace = self.store.db()?;
        let tx = workspace.transaction()?;
        if !crate::Store::authorized_in_db(&tx, &self.id, &self.token, Some(&grant.connection))?
            .grants
            .iter()
            .any(|g| g.permit == grant.permit)
        {
            return Err(denied());
        }
        for (object, columns) in tables {
            let mut fields: Vec<_> = columns
                .iter()
                .filter(|c| c.writable && !sensitive(&c.name, &dynamic.terms))
                .map(|c| c.name.clone())
                .collect();
            // Schema 和表分别编码，防止不同命名空间的同名对象共享字段基线。
            let key = serde_json::to_string(&(&object.schema, &object.name))?;
            let original:Option<String>=tx.query_row("SELECT fields FROM agent_bindings WHERE client=? AND connection=? AND epoch=? AND object=?",params![self.id,grant.connection,dynamic.epoch,key],|r|r.get(0)).optional()?;
            if let Some(raw) = original {
                if !dynamic.future {
                    let original: std::collections::HashSet<String> = serde_json::from_str(&raw)?;
                    fields.retain(|f| original.contains(f));
                }
            } else {
                tx.execute("INSERT INTO agent_bindings(client,connection,epoch,object,fields) VALUES(?,?,?,?,?)",params![self.id,grant.connection,dynamic.epoch,key,serde_json::to_string(&fields)?])?;
            }
            if fields.is_empty() {
                continue;
            }
            let query = dynamic.query
                && columns.iter().any(|c| c.primary_key)
                && columns
                    .iter()
                    .all(|c| !c.primary_key || fields.contains(&c.name));
            grant.objects.push(ObjectGrant {
                name: object.name,
                schema: object.schema,
                fields,
                query,
            });
        }
        tx.commit()?;
        Ok(Some(file))
    }
}
