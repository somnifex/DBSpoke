#![cfg(feature = "integration-dm8")]

use sqlx_core::query::query;
use sqlx_core::row::Row;
use sqlx_core::sql_str::AssertSqlSafe;
use sqlx_dameng::{Dameng, DmGeometry, DmPool};

fn database_url() -> String {
    std::env::var("DM_DATABASE_URL")
        .expect("DM_DATABASE_URL must point to the compose DM8 spatial service")
}

fn ewkb_point(x: f64, y: f64, srid: i32) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(25);
    bytes.push(1);
    bytes.extend_from_slice(&(0x2000_0001_u32).to_le_bytes());
    bytes.extend_from_slice(&srid.to_le_bytes());
    bytes.extend_from_slice(&x.to_le_bytes());
    bytes.extend_from_slice(&y.to_le_bytes());
    bytes
}

#[tokio::test]
async fn spatial_crud_and_roundtrip() {
    let _ = tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
        .with_test_writer()
        .try_init();
    let pool = DmPool::connect(&database_url()).await.expect("connect");

    let _ = query::<Dameng>("DROP TABLE SQLX_DM_SPATIAL_IT")
        .execute(&pool)
        .await;
    query::<Dameng>("CREATE TABLE SQLX_DM_SPATIAL_IT (ID INT PRIMARY KEY, G ST_GEOMETRY)")
        .execute(&pool)
        .await
        .expect("create spatial table");

    let point = DmGeometry::from_wkt("POINT(120 30)")
        .expect("point")
        .with_srid(4326);
    query::<Dameng>("INSERT INTO SQLX_DM_SPATIAL_IT(ID, G) VALUES(?, ?)")
        .bind(1_i32)
        .bind(point.clone())
        .execute(&pool)
        .await
        .expect("insert geometry");

    let row = query::<Dameng>("SELECT DMGEO.ST_AsBinary(G) FROM SQLX_DM_SPATIAL_IT WHERE ID = 1")
        .fetch_one(&pool)
        .await
        .expect("select geometry");

    let wkb = row.try_get::<Vec<u8>, _>(0).expect("geometry as WKB");
    let srid: i32 = query::<Dameng>("SELECT DMGEO.ST_SRID(G) FROM SQLX_DM_SPATIAL_IT WHERE ID = 1")
        .fetch_one(&pool)
        .await
        .unwrap()
        .try_get(0)
        .unwrap();
    let wkt_row = query::<Dameng>("SELECT DMGEO.ST_AsText(G) FROM SQLX_DM_SPATIAL_IT WHERE ID = 1")
        .fetch_one(&pool)
        .await
        .unwrap();
    let wkt: String = wkt_row.try_get(0).unwrap();
    let decoded = DmGeometry::from_wkb_with_srid(wkb.clone(), srid).expect("decode WKB");
    assert_eq!(decoded.srid(), 4326);
    assert_eq!(decoded.to_wkt().expect("to_wkt"), "POINT(120 30)");
    assert_eq!(wkt, "POINT (120 30)");
    assert_eq!(wkb, point.as_wkb());

    let direct_geometry: DmGeometry =
        query::<Dameng>("SELECT G FROM SQLX_DM_SPATIAL_IT WHERE ID = 1")
            .fetch_one(&pool)
            .await
            .expect("select raw geometry")
            .try_get(0)
            .expect("decode raw geometry");
    assert_eq!(direct_geometry.srid(), 4326);
    assert_eq!(direct_geometry.to_wkt().unwrap(), "POINT(120 30)");

    let geometries = [
        (
            2_i32,
            DmGeometry::from_wkt("LINESTRING(120 30,121 31)")
                .unwrap()
                .with_srid(4326),
        ),
        (
            3_i32,
            DmGeometry::from_wkt(
                "POLYGON((119 29,122 29,122 32,119 32,119 29),(120 30,121 30,121 31,120 31,120 30))",
            )
            .unwrap()
            .with_srid(4326),
        ),
        (
            4_i32,
            DmGeometry::from_wkt("MULTIPOINT((119 29),(121 31))")
                .unwrap()
                .with_srid(4326),
        ),
        (
            5_i32,
            DmGeometry::from_wkt("MULTILINESTRING((119 29,120 30),(121 31,122 32))")
                .unwrap()
                .with_srid(4326),
        ),
        (
            6_i32,
            DmGeometry::from_wkt(
                "MULTIPOLYGON(((118 28,119 28,119 29,118 29,118 28)),((120 30,121 30,121 31,120 31,120 30)))",
            )
            .unwrap()
            .with_srid(4326),
        ),
        (
            7_i32,
            DmGeometry::from_wkt(
                "GEOMETRYCOLLECTION(POINT(120 30),LINESTRING(119 29,120 30))",
            )
            .unwrap()
            .with_srid(4326),
        ),
    ];

    for (id, geometry) in &geometries {
        query::<Dameng>("INSERT INTO SQLX_DM_SPATIAL_IT(ID, G) VALUES(?, ?)")
            .bind(*id)
            .bind(geometry.clone())
            .execute(&pool)
            .await
            .expect("insert extended geometry");

        let select_sql =
            format!("SELECT DMGEO.ST_AsBinary(G) FROM SQLX_DM_SPATIAL_IT WHERE ID = {id}");
        let stored_wkb: Vec<u8> = query::<Dameng>(AssertSqlSafe(select_sql))
            .fetch_one(&pool)
            .await
            .expect("select extended geometry")
            .try_get(0)
            .unwrap();
        assert_eq!(stored_wkb, geometry.as_wkb());

        let direct_sql = format!("SELECT G FROM SQLX_DM_SPATIAL_IT WHERE ID = {id}");
        let direct: DmGeometry = query::<Dameng>(AssertSqlSafe(direct_sql))
            .fetch_one(&pool)
            .await
            .expect("select raw extended geometry")
            .try_get(0)
            .expect("decode raw extended geometry");
        assert_eq!(&direct, geometry);
    }

    let ewkb_geometry = DmGeometry::from_wkb(ewkb_point(120.0, 30.0, 4326)).expect("parse EWKB");
    assert_eq!(ewkb_geometry.srid(), 4326);
    query::<Dameng>("INSERT INTO SQLX_DM_SPATIAL_IT(ID, G) VALUES(?, ?)")
        .bind(8_i32)
        .bind(ewkb_geometry.clone())
        .execute(&pool)
        .await
        .expect("insert EWKB geometry");
    let stored_ewkb: Vec<u8> =
        query::<Dameng>("SELECT DMGEO.ST_AsBinary(G) FROM SQLX_DM_SPATIAL_IT WHERE ID = 8")
            .fetch_one(&pool)
            .await
            .expect("select stored EWKB")
            .try_get(0)
            .unwrap();
    assert_eq!(stored_ewkb, ewkb_geometry.as_wkb());
    let direct_ewkb: DmGeometry = query::<Dameng>("SELECT G FROM SQLX_DM_SPATIAL_IT WHERE ID = 8")
        .fetch_one(&pool)
        .await
        .expect("select raw EWKB geometry")
        .try_get(0)
        .unwrap();
    assert_eq!(direct_ewkb, ewkb_geometry);

    let all_rows = query::<Dameng>("SELECT G FROM SQLX_DM_SPATIAL_IT ORDER BY ID")
        .fetch_all(&pool)
        .await
        .expect("select all raw geometries");
    assert_eq!(all_rows.len(), 8);
    for (row, expected) in all_rows.iter().zip(
        std::iter::once(&point)
            .chain(geometries.iter().map(|(_, geometry)| geometry))
            .chain(std::iter::once(&ewkb_geometry)),
    ) {
        assert_eq!(&row.try_get::<DmGeometry, _>(0).unwrap(), expected);
    }

    let predicate_pool = DmPool::connect(&database_url())
        .await
        .expect("predicate pool");
    let matches: i32 = query::<Dameng>(
        "SELECT COUNT(*) FROM SQLX_DM_SPATIAL_IT \
         WHERE ID = 3 AND DMGEO.ST_Intersects(G, ?) = 1",
    )
    .bind(
        DmGeometry::from_wkt("POINT(119.5 29.5)")
            .unwrap()
            .with_srid(4326),
    )
    .fetch_one(&predicate_pool)
    .await
    .expect("spatial predicate")
    .try_get(0)
    .unwrap();
    assert_eq!(matches, 1);

    query::<Dameng>("DROP TABLE SQLX_DM_SPATIAL_IT")
        .execute(&pool)
        .await
        .expect("drop spatial table");
}
