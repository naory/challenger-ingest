//! The one-shot upgrade commands must not overwrite the settings the database was last run with.

use std::process::Command;

use ingest_process::db::{self, Options};

#[test]
fn one_shot_modes_leave_stored_settings_alone() {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("t.sqlite");
    let stored = Options {
        store_json: true,
        types: ["Payment".to_string()].into_iter().collect(),
    };
    {
        let conn = db::open(&db_path).unwrap();
        db::record_types(&conn, &stored).unwrap();
    }
    for flag in ["--classify-sources", "--rebuild-minutes"] {
        let out = Command::new(env!("CARGO_BIN_EXE_ingest-process"))
            .arg("--db")
            .arg(&db_path)
            .arg("--log-dir")
            .arg(dir.path().join("log"))
            .arg("--backfill-dir")
            .arg(dir.path().join("bf"))
            .arg(flag)
            .output()
            .unwrap();
        assert!(out.status.success(), "{flag}: {out:?}");
        assert!(
            !String::from_utf8_lossy(&out.stderr).contains("type filter changed"),
            "{flag} warned about a filter change"
        );
        let conn = db::open(&db_path).unwrap();
        let now = db::load_options(&conn).unwrap();
        assert!(now.store_json, "{flag}");
        assert_eq!(now.types, stored.types, "{flag}");
    }
}
