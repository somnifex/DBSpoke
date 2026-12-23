use dbspoke_core::{
    Change, Driver, NetworkCredentials, NetworkInput, NetworkTarget, Profile, Store,
    apply_network_changes, parse_network_dsn,
};
use serde_json::{Value, json};

async fn sql(target: &NetworkTarget, password: &str, statement: &str) -> Value {
    let output = target
        .execute(
            NetworkCredentials::from_password(password),
            statement,
            false,
            Default::default(),
        )
        .await
        .unwrap();
    assert!(output.error.is_none(), "{:?}", output.error);
    assert!(!output.cancelled && !output.outcome_unknown);
    serde_json::to_value(output).unwrap()
}

async fn browse(profile: &Profile, table: &str) -> Value {
    let target = profile.network.as_ref().unwrap();
    serde_json::to_value(
        target
            .browse(
                profile.network_credentials().unwrap(),
                &target.database,
                table,
                0,
                false,
            )
            .await
            .unwrap(),
    )
    .unwrap()
}

async fn commit(
    profile: &Profile,
    table: &str,
    page: &Value,
    changes: Value,
) -> dbspoke_core::Result<usize> {
    let columns: Vec<String> = page["columns"]
        .as_array()
        .unwrap()
        .iter()
        .map(|column| column["name"].as_str().unwrap().into())
        .collect();
    let changes: Vec<Change> = serde_json::from_value(changes).unwrap();
    apply_network_changes(
        profile,
        &profile.network.as_ref().unwrap().database,
        table,
        &columns,
        changes,
    )
    .await
}

#[tokio::test]
#[ignore = "需要独立 Firebird 权限夹具和系统凭据库，见 Firebird 网格权限验收记录"]
async fn firebird_grid_permissions_and_revoked_drafts() {
    let fixture: Value = serde_json::from_slice(
        &std::fs::read(std::env::var_os("DBSPOKE_FIREBIRD_GRID_FIXTURE").unwrap()).unwrap(),
    )
    .unwrap();
    let folder = std::env::var_os("DBSPOKE_FIREBIRD_GRID_EVIDENCE").map(std::path::PathBuf::from);
    let port = fixture["port"].as_u64().unwrap();
    let database = fixture["database"].as_str().unwrap();
    let password = |name: &str| fixture["passwords"][name].as_str().unwrap().to_owned();
    let workspace = tempfile::tempdir().unwrap();
    let store = Store::open(workspace.path().join("workspace.sqlite3")).unwrap();
    let mut profiles = vec![];
    for (user, key) in [
        ("DB_READER", "reader"),
        ("DB_EDITOR", "editor"),
        ("DB_INSERTER", "inserter"),
        ("DB_DELETER", "deleter"),
        ("SYSDBA", "admin"),
    ] {
        let target = parse_network_dsn(
            &format!("jdbc:firebirdsql://127.0.0.1:{port}/{database}?user={user}"),
            Some(Driver::Firebird),
        )
        .unwrap()
        .target;
        profiles.push(
            store
                .save_network(
                    None,
                    NetworkInput {
                        name: user.into(),
                        target,
                        read_only: false,
                        password: Some(password(key)),
                        ssh_secret: None,
                    },
                )
                .await
                .unwrap(),
        );
    }
    let (reader, editor, inserter, deleter, admin) = (
        &profiles[0],
        &profiles[1],
        &profiles[2],
        &profiles[3],
        &profiles[4],
    );
    let admin_target = admin.network.as_ref().unwrap();
    let mut observations = vec![];
    let baseline = sql(
        admin_target,
        &password("admin"),
        "SELECT ID,LABEL,AMOUNT,PRIVATE_NOTE FROM GR_ROWS ORDER BY ID",
    )
    .await;
    for (profile, insert, update, delete, fields) in [
        (reader, false, false, false, vec![]),
        (editor, false, true, false, vec!["LABEL"]),
        (inserter, true, false, false, vec![]),
        (deleter, false, false, true, vec![]),
        (
            admin,
            true,
            true,
            true,
            vec!["ID", "LABEL", "AMOUNT", "PRIVATE_NOTE"],
        ),
    ] {
        let started = std::time::Instant::now();
        let page = browse(profile, "GR_ROWS").await;
        let elapsed_ms = started.elapsed().as_millis();
        assert_eq!(
            page["gridAccess"],
            json!({"fixedKey":[],"insert":insert,"update":update,"delete":delete,"updateFields":fields})
        );
        assert_eq!(page["editable"], insert || update || delete);
        for column in page["columns"].as_array().unwrap() {
            assert_eq!(
                column["writable"],
                insert || fields.contains(&column["name"].as_str().unwrap())
            );
        }
        observations.push(json!({"check":"account-actions","account":profile.name,"elapsedMs":elapsed_ms,"page":page}));
    }
    let audit = sql(
        admin_target,
        &password("admin"),
        "SELECT COUNT(*) FROM GR_AUDIT",
    )
    .await;
    assert_eq!(audit["results"][0]["rows"][0][0]["value"], "0");
    println!("PASS 五账号增改删及列级权限准确，权限探测未执行 DML 触发器");

    let page = browse(editor, "GR_ROWS").await;
    let row = &page["rows"][0];
    let update = |column, value: Value| json!({"kind":"update","original":row,"values":[{"column":column,"value":value}]});
    let label = |value: &str| update(1, json!({"type":"text","value":value}));
    let amount = update(2, json!({"type":"decimal","value":"1.000"}));
    let error = commit(
        editor,
        "GR_ROWS",
        &page,
        json!([label("must-rollback"), amount]),
    )
    .await
    .unwrap_err();
    assert!(matches!(
        error,
        dbspoke_core::Error::GridChange { index: 1, .. }
    ));
    assert!(error.to_string().contains("字段的更新权限"));
    let after = browse(editor, "GR_ROWS").await;
    assert_eq!(after["rows"], page["rows"]);
    let audit = sql(
        admin_target,
        &password("admin"),
        "SELECT COUNT(*) FROM GR_AUDIT",
    )
    .await;
    assert_eq!(audit["results"][0]["rows"][0][0]["value"], "0");
    println!("PASS 同批允许更新后遇到未授权列，整批数据及触发器写入回滚");
    sql(
        admin_target,
        &password("admin"),
        "REVOKE UPDATE (LABEL) ON GR_ROWS FROM USER DB_EDITOR",
    )
    .await;
    let stale = commit(editor, "GR_ROWS", &page, json!([label("stale-draft")]))
        .await
        .unwrap_err();
    assert!(stale.to_string().contains("写入权限"));
    assert_eq!(browse(editor, "GR_ROWS").await["editable"], false);
    sql(
        admin_target,
        &password("admin"),
        "GRANT UPDATE (LABEL) ON GR_ROWS TO USER DB_EDITOR",
    )
    .await;
    assert_eq!(
        commit(editor, "GR_ROWS", &page, json!([label("permitted")]))
            .await
            .unwrap(),
        1
    );
    let changed = browse(editor, "GR_ROWS").await;
    commit(editor, "GR_ROWS", &changed, json!([{"kind":"update","original":changed["rows"][0],"values":[{"column":1,"value":{"type":"text","value":"alpha"}}]}])).await.unwrap();
    println!("PASS 撤权后旧草稿拒绝，刷新只读，恢复授权后同一目标更新并恢复原值");

    let page = browse(inserter, "GR_ROWS").await;
    assert!(
        commit(
            inserter,
            "GR_ROWS",
            &page,
            json!([{"kind":"delete","original":page["rows"][0]}])
        )
        .await
        .is_err()
    );
    commit(inserter, "GR_ROWS", &page, json!([{"kind":"insert","values":[{"column":0,"value":{"type":"integer","value":"99"}},{"column":1,"value":{"type":"text","value":"insert-only"}}]}])).await.unwrap();
    let page = browse(deleter, "GR_ROWS").await;
    let row = page["rows"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row[0]["value"] == "99")
        .unwrap();
    assert!(commit(deleter, "GR_ROWS", &page, json!([{"kind":"update","original":row,"values":[{"column":1,"value":{"type":"text","value":"forbidden"}}]}])).await.is_err());
    sql(
        admin_target,
        &password("admin"),
        "UPDATE GR_ROWS SET LABEL='concurrent' WHERE ID=99",
    )
    .await;
    let error = commit(
        deleter,
        "GR_ROWS",
        &page,
        json!([{"kind":"delete","original":row}]),
    )
    .await
    .unwrap_err();
    assert!(error.to_string().contains("行已变化"));
    let current = browse(deleter, "GR_ROWS").await;
    let current_row = current["rows"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row[0]["value"] == "99")
        .unwrap();
    commit(
        deleter,
        "GR_ROWS",
        &current,
        json!([{"kind":"delete","original":current_row}]),
    )
    .await
    .unwrap();
    println!("PASS 仅 INSERT 和仅 DELETE 分别执行获准动作，其他动作及过期原行拒绝");

    let quoted = "GR\"ROWS";
    let page = browse(admin, quoted).await;
    assert_eq!(page["columns"][2]["writable"], false);
    assert_eq!(page["gridAccess"]["updateFields"], json!(["ID", "A\"B"]));
    commit(admin, quoted, &page, json!([{"kind":"insert","values":[]}]))
        .await
        .unwrap();
    let added = browse(admin, quoted).await;
    assert_eq!(added["rows"][0][0]["value"], "41");
    commit(admin, quoted, &added, json!([{"kind":"update","original":added["rows"][0],"values":[{"column":1,"value":{"type":"text","value":"quoted"}}]}])).await.unwrap();
    let changed = browse(admin, quoted).await;
    commit(
        admin,
        quoted,
        &changed,
        json!([{"kind":"delete","original":changed["rows"][0]}]),
    )
    .await
    .unwrap();
    println!("PASS 双引号表列名称、计算列、默认值新增及管理员更新删除");

    let readonly = admin_target
        .browse(
            admin.network_credentials().unwrap(),
            database,
            "GR_ROWS",
            0,
            true,
        )
        .await
        .unwrap();
    let readonly = serde_json::to_value(readonly).unwrap();
    assert_eq!(readonly["editable"], false);
    assert!(readonly.get("gridAccess").is_none());
    let denied = reader
        .network
        .as_ref()
        .unwrap()
        .execute(
            reader.network_credentials().unwrap(),
            "UPDATE GR_ROWS SET LABEL='forbidden' WHERE ID=1",
            false,
            Default::default(),
        )
        .await
        .unwrap();
    assert!(denied.error.as_ref().unwrap().contains("权限不足"));
    assert!(denied.error.as_ref().unwrap().contains("SQLCODE -551"));
    assert!(!denied.error.as_ref().unwrap().contains(database));
    println!("PASS 客户端只读独立关闭编辑，SQL 权限错误说明脱敏");

    let wide = browse(admin, "GR_WIDE").await;
    let started = std::time::Instant::now();
    let wide_again = browse(admin, "GR_WIDE").await;
    assert_eq!(
        wide_again["gridAccess"]["updateFields"]
            .as_array()
            .unwrap()
            .len(),
        101
    );
    assert_eq!(wide["columns"].as_array().unwrap().len(), 101);
    observations.push(json!({"check":"101-columns","elapsedMs":started.elapsed().as_millis()}));
    println!("PASS 101 列权限探测完成，记录本机耗时");
    let terminal = sql(
        admin_target,
        &password("admin"),
        "SELECT ID,LABEL,AMOUNT,PRIVATE_NOTE FROM GR_ROWS ORDER BY ID",
    )
    .await;
    assert_eq!(terminal["results"], baseline["results"]);
    sql(admin_target, &password("admin"), "DELETE FROM GR_AUDIT").await;
    if let Some(folder) = folder {
        std::fs::write(
            folder.join("grid-observations.json"),
            serde_json::to_vec_pretty(&observations).unwrap(),
        )
        .unwrap();
    }
    for profile in &profiles {
        store.delete(&profile.id).unwrap();
    }
    drop(profiles);
    drop(store);
    workspace.close().unwrap();
    println!("PASS 原数据恢复，连接、系统凭据引用及临时工作区清理");
}
