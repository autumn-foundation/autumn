//! `autumn fleet` (issue #3232) through the real binary, against a temp fleet
//! root.
//!
//! The `SQLite` build runs every subcommand. The default (Postgres) build only
//! checks that the command tells the operator which build to use.
//!
//!   `cargo test -p autumn-cli --no-default-features --features sqlite --test cli_tests fleet_cli`

use std::path::Path;
use std::process::Command;

const fn autumn_bin() -> &'static str {
    env!("CARGO_BIN_EXE_autumn")
}

fn run_autumn(dir: &Path, args: &[&str]) -> (String, String, Option<i32>) {
    let output = Command::new(autumn_bin())
        .args(args)
        .current_dir(dir)
        .env("AUTUMN_ENV", "dev")
        .env("AUTUMN_MANIFEST_DIR", dir)
        .output()
        .expect("failed to run autumn");
    (
        String::from_utf8_lossy(&output.stdout).into_owned(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
        output.status.code(),
    )
}

#[cfg(not(feature = "sqlite"))]
#[test]
fn fleet_in_the_postgres_build_names_the_sqlite_build() {
    let tmp = tempfile::tempdir().unwrap();
    let (_, stderr, code) = run_autumn(tmp.path(), &["fleet", "list"]);
    assert_eq!(code, Some(1), "{stderr}");
    assert!(stderr.contains("--features sqlite"), "{stderr}");
}

#[cfg(feature = "sqlite")]
mod sqlite {
    use std::path::{Path, PathBuf};
    use std::sync::Arc;
    use std::time::Duration;

    use autumn_web::config::DatabaseFleetConfig;
    use autumn_web::db::fleet::DatabaseFleet;
    use autumn_web::db::fleet_replication::FleetReplication;
    use autumn_web::fleet_layout::FleetMode;
    use autumn_web::replication::{FileDestination, ReplicaDestination, ReplicationSettings};
    use diesel::connection::SimpleConnection as _;
    use diesel::{Connection as _, QueryableByName, RunQueryDsl as _, SqliteConnection};

    use super::run_autumn;

    fn run_ok(dir: &Path, args: &[&str]) -> (String, String) {
        let (stdout, stderr, code) = run_autumn(dir, args);
        assert_eq!(
            code,
            Some(0),
            "autumn {args:?} failed\nstdout: {stdout}\nstderr: {stderr}"
        );
        (stdout, stderr)
    }

    fn run_err(dir: &Path, args: &[&str]) -> String {
        let (stdout, stderr, code) = run_autumn(dir, args);
        assert_eq!(
            code,
            Some(1),
            "autumn {args:?} must fail\nstdout: {stdout}\nstderr: {stderr}"
        );
        stderr
    }

    /// A project directory: `autumn.toml`, a `migrations/` directory with one
    /// app migration, and a tenant fleet under `fleet/` (relative, as an app
    /// usually writes it).
    struct App {
        _tmp: tempfile::TempDir,
        dir: PathBuf,
    }

    impl App {
        fn new(extra_toml: &str) -> Self {
            let tmp = tempfile::tempdir().unwrap();
            let dir = tmp.path().join("app");
            let migration = dir.join("migrations/20260101000000_create_notes");
            std::fs::create_dir_all(&migration).unwrap();
            std::fs::write(
                migration.join("up.sql"),
                "CREATE TABLE notes (body TEXT NOT NULL);",
            )
            .unwrap();
            std::fs::write(migration.join("down.sql"), "DROP TABLE notes;").unwrap();
            std::fs::write(
                dir.join("autumn.toml"),
                format!(
                    "[database]\nurl = \"sqlite://{}\"\n\n[database.fleet]\nmode = \"tenant\"\n\
                     root = \"fleet\"\n\n{extra_toml}",
                    tmp.path().join("control.db").display()
                ),
            )
            .unwrap();
            Self { _tmp: tmp, dir }
        }

        fn root(&self) -> PathBuf {
            self.dir.join("fleet")
        }

        fn config(&self) -> DatabaseFleetConfig {
            DatabaseFleetConfig {
                mode: FleetMode::Tenant,
                root: self.root().display().to_string(),
                path: None,
                max_open: 8,
                max_resident_bytes: 0,
                pool_size: 2,
                create_on_demand: None,
                idle_close_secs: 0,
                restore_missing: false,
                ownership: None,
                replica_retention_after_delete: std::time::Duration::ZERO,
                restore_check_sample: 0,
                replication_workers: 4,
                replica_key: None,
                min_residency: std::time::Duration::from_secs(2),
                max_open_policy: autumn_web::config::FleetMaxOpenPolicy::Soft,
                mmap_size: 0,
                cache_size_kib: 0,
            }
        }

        /// A fleet as the app builds it: its migrations and the framework sets.
        fn fleet(&self) -> DatabaseFleet {
            let source =
                diesel_migrations::FileBasedMigrations::from_path(self.dir.join("migrations"))
                    .unwrap();
            DatabaseFleet::builder(self.config())
                .migration_source("app", source)
                .framework_migrations()
                .build()
                .unwrap()
        }

        /// A fleet with no migrations: databases that `fleet migrate` must
        /// bring up to date.
        fn bare_fleet(&self) -> DatabaseFleet {
            DatabaseFleet::builder(self.config()).build().unwrap()
        }

        fn path(&self, tenant: &str) -> PathBuf {
            let fleet = self.bare_fleet();
            fleet.path_of(&fleet.key_for(tenant).unwrap())
        }

        fn provision(&self, fleet: &DatabaseFleet, tenants: &[&str], rows: usize) {
            runtime().block_on(async {
                for tenant in tenants {
                    let key = fleet.key_for(tenant).unwrap();
                    fleet.provision(&key).await.unwrap();
                }
                fleet.close_all().await;
            });
            for tenant in tenants {
                for n in 0..rows {
                    exec(
                        &self.path(tenant),
                        &format!("INSERT INTO notes VALUES ('{n}')"),
                    );
                }
            }
        }
    }

    fn runtime() -> tokio::runtime::Runtime {
        tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .unwrap()
    }

    fn connect(path: &Path) -> SqliteConnection {
        SqliteConnection::establish(path.to_str().unwrap()).unwrap()
    }

    fn exec(path: &Path, sql: &str) {
        connect(path).batch_execute(sql).unwrap();
    }

    fn count_notes(path: &Path) -> i64 {
        #[derive(QueryableByName)]
        struct Count {
            #[diesel(sql_type = diesel::sql_types::BigInt)]
            n: i64,
        }
        diesel::sql_query("SELECT COUNT(*) AS n FROM notes")
            .get_result::<Count>(&mut connect(path))
            .unwrap()
            .n
    }

    fn has_table(path: &Path, table: &str) -> bool {
        connect(path)
            .batch_execute(&format!("SELECT 1 FROM {table}"))
            .is_ok()
    }

    #[test]
    fn fleet_list_reports_every_database() {
        let app = App::new("");
        app.provision(&app.fleet(), &["acme", "globex"], 1);

        let (stdout, _) = run_ok(&app.dir, &["fleet", "list"]);
        assert!(stdout.contains("tenant:acme"), "{stdout}");
        assert!(stdout.contains("tenant:globex"), "{stdout}");

        let (stdout, _) = run_ok(&app.dir, &["fleet", "list", "--open", "--json"]);
        let rows: Vec<serde_json::Value> = serde_json::from_str(&stdout).expect(&stdout);
        assert_eq!(rows.len(), 2, "{stdout}");
        let acme = &rows[0];
        assert_eq!(acme["key"], "tenant:acme");
        assert_eq!(acme["identity"], "tenant:acme");
        assert!(acme["bytes"].as_u64().unwrap() > 0, "{stdout}");
        assert_eq!(acme["migration_version"], "20260101000000", "{stdout}");
        assert_eq!(acme["pending"], 0, "{stdout}");
        assert!(
            Path::new(acme["path"].as_str().unwrap()).ends_with("acme.db"),
            "{stdout}"
        );

        // Without --open, nothing is read from the files.
        let (stdout, _) = run_ok(&app.dir, &["fleet", "list", "--json"]);
        let rows: Vec<serde_json::Value> = serde_json::from_str(&stdout).expect(&stdout);
        assert!(rows[0].get("identity").is_none(), "{stdout}");

        // A file that is not a database: its row has the error, and the
        // command exits non-zero after it prints every row.
        let junk = app.path("initech");
        std::fs::create_dir_all(junk.parent().unwrap()).unwrap();
        std::fs::write(&junk, b"not a database, not at all, no").unwrap();
        let (stdout, stderr, code) = run_autumn(&app.dir, &["fleet", "list", "--open"]);
        assert_eq!(code, Some(1), "{stderr}");
        assert!(stdout.contains("tenant:acme"), "{stdout}");
        assert!(stdout.contains("tenant:initech"), "{stdout}");
        assert!(stderr.contains("1 of 3"), "{stderr}");
    }

    #[test]
    fn fleet_refuses_a_missing_root_and_creates_nothing() {
        let app = App::new("[replication]\nenabled = true\npath = \"replicas\"\n");
        let dest = app.dir.join("copy.db");
        for args in [
            vec!["fleet", "list"],
            vec!["fleet", "migrate"],
            vec!["fleet", "backup", "tenant:acme", dest.to_str().unwrap()],
            vec!["fleet", "delete", "tenant:acme", "--force"],
            vec!["fleet", "restore", "tenant:acme", "--force"],
        ] {
            let stderr = run_err(&app.dir, &args);
            assert!(stderr.contains("does not exist"), "{args:?}: {stderr}");
            assert!(!app.root().exists(), "{args:?} created the fleet root");
        }
    }

    #[test]
    fn fleet_resolves_the_profile_overlay() {
        let app = App::new("[profile.staging.database.fleet]\nroot = \"staging-fleet\"\n");
        std::fs::create_dir_all(app.dir.join("staging-fleet")).unwrap();
        let output = std::process::Command::new(super::autumn_bin())
            .args(["fleet", "list", "--profile", "staging"])
            .current_dir(&app.dir)
            .env_remove("AUTUMN_ENV")
            .env_remove("AUTUMN_PROFILE")
            .env("AUTUMN_MANIFEST_DIR", &app.dir)
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "{stderr}");
        assert!(stderr.contains("staging-fleet"), "{stderr}");
    }

    #[test]
    fn fleet_needs_a_fleet_section() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(
            tmp.path().join("autumn.toml"),
            "[database]\nurl = \"sqlite://control.db\"\n",
        )
        .unwrap();
        let stderr = run_err(tmp.path(), &["fleet", "list"]);
        assert!(stderr.contains("[database.fleet]"), "{stderr}");
    }

    #[test]
    fn fleet_migrate_applies_pending_migrations_to_every_database() {
        let app = App::new("");
        let bare = app.bare_fleet();
        runtime().block_on(async {
            for tenant in ["acme", "globex", "initech"] {
                bare.provision(&bare.key_for(tenant).unwrap())
                    .await
                    .unwrap();
            }
            bare.close_all().await;
        });

        // One key first.
        let (_, stderr) = run_ok(&app.dir, &["fleet", "migrate", "--key", "tenant:acme"]);
        assert!(stderr.contains("tenant:acme"), "{stderr}");
        assert!(has_table(&app.path("acme"), "notes"));
        assert!(!has_table(&app.path("globex"), "notes"));

        // Then the rest, two at a time.
        run_ok(&app.dir, &["fleet", "migrate", "--concurrency", "2"]);
        for tenant in ["acme", "globex", "initech"] {
            let path = app.path(tenant);
            assert!(has_table(&path, "notes"), "{tenant}");
            assert!(has_table(&path, "_autumn_version_history"), "{tenant}");
            assert!(
                !has_table(&path, "api_tokens"),
                "{tenant}: control-plane tables stay on the control database"
            );
        }

        // Boot finds nothing left to apply.
        runtime().block_on(async {
            let boot = DatabaseFleet::builder(app.config())
                .migration_source(
                    "app",
                    diesel_migrations::FileBasedMigrations::from_path(app.dir.join("migrations"))
                        .unwrap(),
                )
                .framework_migrations()
                .apply_migrations_on_open(false)
                .build()
                .unwrap();
            boot.open(&boot.key_for("globex").unwrap()).await.unwrap();
            boot.close_all().await;
        });
    }

    /// Write one migration under `dir/<sub>/`.
    fn write_migration(dir: &Path, sub: &str, name: &str, table: &str) {
        let migration = dir.join(sub).join(name);
        std::fs::create_dir_all(&migration).unwrap();
        std::fs::write(
            migration.join("up.sql"),
            format!("CREATE TABLE {table} (id INTEGER);"),
        )
        .unwrap();
        std::fs::write(migration.join("down.sql"), format!("DROP TABLE {table};")).unwrap();
    }

    /// `migrations-shards/` reaches each fleet database, as a
    /// `MigrationScope::Shards` set does at boot. `migrations-control/` does
    /// not, as a `MigrationScope::Control` set does not.
    #[test]
    fn fleet_migrate_applies_the_shard_directory_and_never_the_control_directory() {
        let app = App::new("");
        app.provision(&app.bare_fleet(), &["acme"], 0);
        write_migration(
            &app.dir,
            "migrations-shards",
            "20260102000000_create_orders",
            "orders",
        );
        write_migration(
            &app.dir,
            "migrations-control",
            "20260103000000_create_tenants",
            "tenants",
        );

        run_ok(&app.dir, &["fleet", "migrate"]);
        let path = app.path("acme");
        assert!(has_table(&path, "notes"));
        assert!(has_table(&path, "orders"));
        assert!(!has_table(&path, "tenants"), "a control set stays off");

        // `fleet list --open` counts the shard directory, and a second
        // migrate is clean: the check of unknown versions knows it.
        let (stdout, _) = run_ok(&app.dir, &["fleet", "list", "--open", "--json"]);
        assert!(stdout.contains("\"pending\":0"), "{stdout}");
        run_ok(&app.dir, &["fleet", "migrate"]);
    }

    #[test]
    fn fleet_migrate_reports_each_failure_and_exits_non_zero() {
        let app = App::new("");
        app.provision(&app.bare_fleet(), &["acme"], 0);
        // A file copied by hand onto another key's path.
        let copy = app.path("globex");
        std::fs::create_dir_all(copy.parent().unwrap()).unwrap();
        std::fs::copy(app.path("acme"), &copy).unwrap();

        let stderr = run_err(&app.dir, &["fleet", "migrate"]);
        assert!(
            stderr.contains("tenant:globex identifies itself as tenant:acme"),
            "{stderr}"
        );
        assert!(stderr.contains("1 of 2"), "{stderr}");
        assert!(has_table(&app.path("acme"), "notes"), "the others migrate");
    }

    #[test]
    fn fleet_migrate_refuses_a_version_boot_could_record_differently() {
        let app = App::new("");
        app.provision(&app.bare_fleet(), &["acme"], 0);
        // The version of the framework's derivations migration.
        let shared = app.dir.join("migrations/20260907101530_create_tags");
        std::fs::create_dir_all(&shared).unwrap();
        std::fs::write(shared.join("up.sql"), "CREATE TABLE tags (id INTEGER);").unwrap();
        std::fs::write(shared.join("down.sql"), "DROP TABLE tags;").unwrap();

        let stderr = run_err(&app.dir, &["fleet", "migrate"]);
        assert!(stderr.contains("20260907101530_create_tags"), "{stderr}");
        assert!(stderr.contains("AUTUMN_MIGRATE=1"), "{stderr}");
        assert!(
            !has_table(&app.path("acme"), "notes"),
            "nothing was applied"
        );
    }

    #[test]
    fn fleet_migrate_refuses_a_database_another_set_migrated() {
        let app = App::new("");
        app.provision(&app.fleet(), &["acme", "globex"], 0);
        // A plugin set recorded this version at boot.
        exec(
            &app.path("globex"),
            "INSERT INTO __diesel_schema_migrations (version) VALUES ('20990101000000')",
        );

        let stderr = run_err(&app.dir, &["fleet", "migrate"]);
        assert!(stderr.contains("tenant:globex: 20990101000000"), "{stderr}");
        assert!(stderr.contains("AUTUMN_MIGRATE=1"), "{stderr}");
        // Only the clean database, by key.
        run_ok(&app.dir, &["fleet", "migrate", "--key", "tenant:acme"]);
    }

    #[test]
    fn fleet_refuses_a_database_config_boot_refuses() {
        let app =
            App::new("[[database.shards]]\nname = \"s1\"\nprimary_url = \"sqlite://s1.db\"\n");
        std::fs::create_dir_all(app.root()).unwrap();
        let stderr = run_err(&app.dir, &["fleet", "list"]);
        assert!(
            stderr.contains("Invalid [database] configuration"),
            "{stderr}"
        );
        assert!(stderr.contains("database.shards"), "{stderr}");
    }

    #[test]
    fn fleet_migrate_stops_when_a_database_cannot_be_checked() {
        let app = App::new("");
        app.provision(&app.bare_fleet(), &["acme"], 0);
        let junk = app.path("initech");
        std::fs::create_dir_all(junk.parent().unwrap()).unwrap();
        std::fs::write(&junk, b"not a database, not at all, no").unwrap();

        let stderr = run_err(&app.dir, &["fleet", "migrate"]);
        assert!(
            stderr.contains("could not check tenant:initech"),
            "{stderr}"
        );
        assert!(
            !has_table(&app.path("acme"), "notes"),
            "nothing was migrated"
        );
        let stderr = run_err(&app.dir, &["fleet", "migrate", "--key", "tenant:globex"]);
        assert!(stderr.contains("tenant:globex does not exist"), "{stderr}");
    }

    #[test]
    fn fleet_refuses_a_control_database_inside_the_root() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("fleet");
        std::fs::create_dir(&root).unwrap();
        std::fs::write(
            tmp.path().join("autumn.toml"),
            format!(
                "[database]\nurl = \"sqlite://{}\"\n\n[database.fleet]\nmode = \"tenant\"\n\
                 root = \"fleet\"\n",
                root.join("control.db").display()
            ),
        )
        .unwrap();
        let stderr = run_err(tmp.path(), &["fleet", "list"]);
        assert!(stderr.contains("control database"), "{stderr}");
    }

    /// A default ACL on the directory overrides the umask. The copy must
    /// still give no other user access.
    #[cfg(target_os = "linux")]
    #[test]
    fn fleet_backup_ignores_a_default_acl() {
        use std::os::unix::fs::PermissionsExt as _;
        let app = App::new("");
        app.provision(&app.fleet(), &["acme"], 1);
        let out = app.dir.join("exports");
        std::fs::create_dir(&out).unwrap();
        let acl = std::process::Command::new("setfacl")
            .args(["-d", "-m", "u:nobody:r"])
            .arg(&out)
            .status();
        if !acl.is_ok_and(|s| s.success()) {
            eprintln!("skipped: setfacl is not available here");
            return;
        }
        let dest = out.join("acme.db");

        run_ok(
            &app.dir,
            &["fleet", "backup", "tenant:acme", dest.to_str().unwrap()],
        );
        // On a file with an ACL the group bits are the ACL mask: `---`
        // stops the inherited `user:nobody:r--` entry.
        let mode = std::fs::metadata(&dest).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600, "only the owner reads the copy");
    }

    /// A symlinked directory on the way is resolved once, at the check; the
    /// copy goes to the directory that was checked.
    #[cfg(unix)]
    #[test]
    fn fleet_backup_resolves_a_symlinked_directory() {
        let app = App::new("");
        app.provision(&app.fleet(), &["acme"], 2);
        let real = app.dir.join("exports-real");
        std::fs::create_dir(&real).unwrap();
        let via = app.dir.join("exports-link");
        std::os::unix::fs::symlink(&real, &via).unwrap();
        let dest = via.join("acme.db");

        run_ok(
            &app.dir,
            &["fleet", "backup", "tenant:acme", dest.to_str().unwrap()],
        );
        assert_eq!(count_notes(&real.join("acme.db")), 2);
    }

    #[test]
    fn fleet_backup_writes_a_copy() {
        let app = App::new("");
        app.provision(&app.fleet(), &["acme"], 3);
        let dest = app.dir.join("acme-export.db");

        // `tenant/<id>` is accepted as well as the canonical `tenant:<id>`.
        run_ok(
            &app.dir,
            &["fleet", "backup", "tenant/acme", dest.to_str().unwrap()],
        );
        assert_eq!(count_notes(&dest), 3);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = std::fs::metadata(&dest).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600, "only the owner reads the copy");
        }

        let stderr = run_err(
            &app.dir,
            &["fleet", "backup", "tenant:acme", dest.to_str().unwrap()],
        );
        assert!(stderr.contains("already exists"), "{stderr}");

        // A file or a dangling symlink another user put at the path is never
        // written through.
        let planted = app.dir.join("planted.db");
        std::fs::write(&planted, b"").unwrap();
        let stderr = run_err(
            &app.dir,
            &["fleet", "backup", "tenant:acme", planted.to_str().unwrap()],
        );
        assert!(stderr.contains("already exists"), "{stderr}");
        assert_eq!(std::fs::metadata(&planted).unwrap().len(), 0);
        #[cfg(unix)]
        {
            let link = app.dir.join("link.db");
            let target = app.dir.join("target.db");
            std::os::unix::fs::symlink(&target, &link).unwrap();
            let stderr = run_err(
                &app.dir,
                &["fleet", "backup", "tenant:acme", link.to_str().unwrap()],
            );
            assert!(stderr.contains("already exists"), "{stderr}");
            assert!(!target.exists(), "the link was not followed");
        }
        // Another user could swap the staging directory in a shared
        // directory without the sticky bit.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let shared = app.dir.join("shared");
            std::fs::create_dir(&shared).unwrap();
            std::fs::set_permissions(&shared, std::fs::Permissions::from_mode(0o777)).unwrap();
            let into = shared.join("acme.db");
            let stderr = run_err(
                &app.dir,
                &["fleet", "backup", "tenant:acme", into.to_str().unwrap()],
            );
            assert!(stderr.contains("writable by other users"), "{stderr}");
            assert!(!into.exists());
            // A private directory under the shared one: the shared one can
            // still rename it.
            let private = shared.join("private");
            std::fs::create_dir(&private).unwrap();
            let nested = private.join("acme.db");
            let stderr = run_err(
                &app.dir,
                &["fleet", "backup", "tenant:acme", nested.to_str().unwrap()],
            );
            assert!(stderr.contains("writable by other users"), "{stderr}");
            assert!(!nested.exists());
            // The sticky bit (as on /tmp) stops the swap.
            std::fs::set_permissions(&shared, std::fs::Permissions::from_mode(0o1777)).unwrap();
            run_ok(
                &app.dir,
                &["fleet", "backup", "tenant:acme", into.to_str().unwrap()],
            );
            assert_eq!(count_notes(&into), 3);
        }
        let leftovers: Vec<_> = std::fs::read_dir(&app.dir)
            .unwrap()
            .filter_map(Result::ok)
            .filter(|e| {
                e.file_name()
                    .to_string_lossy()
                    .starts_with(".autumn-fleet-backup")
            })
            .collect();
        assert!(leftovers.is_empty(), "the staging directory is removed");

        let other = app.dir.join("missing.db");
        let stderr = run_err(
            &app.dir,
            &["fleet", "backup", "tenant:initech", other.to_str().unwrap()],
        );
        assert!(stderr.contains("does not exist"), "{stderr}");
        assert!(!app.path("initech").exists(), "backup never creates");
        assert!(!other.exists());

        let stderr = run_err(
            &app.dir,
            &["fleet", "backup", "Tenant:ACME", other.to_str().unwrap()],
        );
        assert!(stderr.contains("not a database name"), "{stderr}");
    }

    #[test]
    fn fleet_delete_needs_force_and_removes_the_database() {
        let app = App::new("");
        app.provision(&app.fleet(), &["acme", "globex"], 1);
        let path = app.path("acme");

        let stderr = run_err(&app.dir, &["fleet", "delete", "tenant:acme"]);
        assert!(stderr.contains("--force"), "{stderr}");
        assert!(path.is_file());

        run_ok(&app.dir, &["fleet", "delete", "tenant:acme", "--force"]);
        assert!(!path.exists());
        assert!(app.path("globex").is_file(), "only the named database");

        let stderr = run_err(&app.dir, &["fleet", "delete", "tenant:acme", "--force"]);
        assert!(stderr.contains("does not exist"), "{stderr}");
    }

    #[test]
    fn fleet_import_puts_a_backup_back() {
        let app = App::new("");
        app.provision(&app.fleet(), &["acme"], 2);
        let backup = app.dir.join("acme-backup.db");
        run_ok(
            &app.dir,
            &["fleet", "backup", "tenant:acme", backup.to_str().unwrap()],
        );

        let stderr = run_err(
            &app.dir,
            &["fleet", "import", "tenant:acme", backup.to_str().unwrap()],
        );
        assert!(stderr.contains("already has a database"), "{stderr}");

        run_ok(&app.dir, &["fleet", "delete", "tenant:acme", "--force"]);
        run_ok(
            &app.dir,
            &["fleet", "import", "tenant/acme", backup.to_str().unwrap()],
        );
        assert_eq!(count_notes(&app.path("acme")), 2);
        assert!(backup.is_file(), "the source stays");

        let stderr = run_err(
            &app.dir,
            &["fleet", "import", "tenant:globex", backup.to_str().unwrap()],
        );
        assert!(stderr.contains("tenant:acme"), "{stderr}");
        assert!(!app.path("globex").exists(), "nothing is published");

        let stderr = run_err(&app.dir, &["fleet", "import", "tenant:globex", "absent.db"]);
        assert!(stderr.contains("is not a file"), "{stderr}");
    }

    #[test]
    fn fleet_import_refuses_a_fleet_with_ownership() {
        let app = App::new("[database.fleet.ownership]\nowner = \"host-a\"\n");
        app.provision(&app.fleet(), &["acme"], 1);
        let backup = app.dir.join("acme-backup.db");
        run_ok(
            &app.dir,
            &["fleet", "backup", "tenant:acme", backup.to_str().unwrap()],
        );
        let stderr = run_err(
            &app.dir,
            &["fleet", "import", "tenant:globex", backup.to_str().unwrap()],
        );
        assert!(stderr.contains("DatabaseFleet::import"), "{stderr}");
        assert!(!app.path("globex").exists());
    }

    #[test]
    fn fleet_delete_refuses_a_database_open_elsewhere() {
        let app = App::new("");
        app.provision(&app.fleet(), &["acme"], 1);
        let path = app.path("acme");
        // A live app: another process with the file open.
        let mut live = connect(&path);
        live.batch_execute("SELECT 1 FROM notes").unwrap();

        let stderr = run_err(&app.dir, &["fleet", "delete", "tenant:acme", "--force"]);
        assert!(stderr.contains("open in another process"), "{stderr}");
        assert!(path.is_file(), "nothing was removed");

        // The app closes the database: the delete goes through.
        drop(live);
        run_ok(&app.dir, &["fleet", "delete", "tenant:acme", "--force"]);
        assert!(!path.exists());
    }

    /// The `fleet_replication` setup: a fleet that ships to a local replica
    /// directory, under the root `autumn.toml`'s `[replication]` resolves to.
    fn replicated_fleet(app: &App, replicas: &Path) -> (DatabaseFleet, Arc<FleetReplication>) {
        replicated_fleet_keyed(app, replicas, None)
    }

    /// As [`replicated_fleet`], with the replica key template `template`.
    fn replicated_fleet_keyed(
        app: &App,
        replicas: &Path,
        template: Option<&str>,
    ) -> (DatabaseFleet, Arc<FleetReplication>) {
        let fleet = app.fleet();
        let destination: Arc<dyn ReplicaDestination> =
            Arc::new(FileDestination::new(replicas).unwrap());
        let settings = ReplicationSettings {
            database_path: PathBuf::new(),
            root: autumn_web::replication::segment::root_prefix(Some("app"), "dev"),
            sync_interval: Duration::from_secs(1),
            snapshot_interval: Duration::from_secs(3600),
            max_wal_bytes: 4 * 1024 * 1024,
            retention: Duration::from_secs(24 * 3600),
            verify_interval: None,
        };
        let replication = FleetReplication::new(
            destination,
            settings,
            Duration::from_secs(30),
            false,
            Arc::new(autumn_web::time::SystemClock),
        );
        let replication = Arc::new(match template {
            Some(raw) => replication
                .with_replica_key(
                    autumn_web::fleet_layout::ReplicaKeyTemplate::parse(raw, FleetMode::Tenant)
                        .unwrap(),
                )
                .unwrap(),
            None => replication,
        });
        assert!(fleet.install_replication(Arc::clone(&replication)).is_ok());
        (fleet, replication)
    }

    #[test]
    fn fleet_restore_rebuilds_a_database_from_its_replica() {
        let tmp = tempfile::tempdir().unwrap();
        let replicas = tmp.path().join("replicas");
        let app = App::new(&format!(
            "[replication]\nenabled = true\npath = \"{}\"\nprefix = \"app\"\n",
            replicas.display()
        ));
        let (fleet, replication) = replicated_fleet(&app, &replicas);
        let rt = runtime();
        let before_second = rt.block_on(async {
            let key = fleet.key_for("acme").unwrap();
            let db = fleet.provision(&key).await.unwrap();
            // Written while the fleet holds the database open, so the
            // replicator ships the frames.
            exec(db.path(), "INSERT INTO notes VALUES ('first')");
            let ticker = Arc::clone(&replication);
            tokio::task::spawn_blocking(move || ticker.tick_all())
                .await
                .unwrap();
            // A restore plans by millisecond timestamps.
            tokio::time::sleep(Duration::from_millis(100)).await;
            let between = jiff::Timestamp::now();
            tokio::time::sleep(Duration::from_millis(100)).await;
            exec(db.path(), "INSERT INTO notes VALUES ('second')");
            drop(db);
            // Closing ships the last frames.
            fleet.close_all().await;
            between
        });
        let path = app.path("acme");
        assert_eq!(count_notes(&path), 2);
        exec(&path, "DELETE FROM notes");

        // Destructive: needs --force.
        let stderr = run_err(&app.dir, &["fleet", "restore", "tenant:acme"]);
        assert!(stderr.contains("--force"), "{stderr}");
        assert_eq!(count_notes(&path), 0, "nothing was restored");

        let (_, stderr) = run_ok(&app.dir, &["fleet", "restore", "tenant:acme", "--force"]);
        assert!(stderr.contains("integrity verified"), "{stderr}");
        assert_eq!(count_notes(&path), 2);

        // Point in time.
        let at = autumn_web::time::compat::rfc3339(before_second);
        run_ok(
            &app.dir,
            &[
                "fleet",
                "restore",
                "tenant:acme",
                "--timestamp",
                &at,
                "--force",
            ],
        );
        assert_eq!(count_notes(&path), 1);

        // A lost volume: the file is gone, the replica is not. The operator
        // makes the new root.
        std::fs::remove_dir_all(app.root()).unwrap();
        std::fs::create_dir(app.root()).unwrap();
        run_ok(&app.dir, &["fleet", "restore", "tenant:acme", "--force"]);
        assert_eq!(count_notes(&path), 2);

        let stderr = run_err(
            &app.dir,
            &[
                "fleet",
                "restore",
                "tenant:acme",
                "--timestamp",
                "yesterday",
                "--force",
            ],
        );
        assert!(stderr.contains("RFC 3339"), "{stderr}");

        let stderr = run_err(&app.dir, &["fleet", "restore", "tenant:globex", "--force"]);
        assert!(
            stderr.contains("tenant:globex has no replica under app/dev/fleet/tenant/globex"),
            "{stderr}"
        );
    }

    /// Ship `acme` to `replicas` from a fleet the test holds, then close it.
    fn ship_acme(app: &App, replicas: &Path) {
        let (fleet, _) = replicated_fleet(app, replicas);
        runtime().block_on(async {
            let key = fleet.key_for("acme").unwrap();
            let db = fleet.provision(&key).await.unwrap();
            exec(db.path(), "INSERT INTO notes VALUES ('offsite')");
            drop(db);
            fleet.close_all().await;
        });
    }

    /// Files under `dir`, at any depth.
    fn count_files(dir: &Path) -> usize {
        std::fs::read_dir(dir).map_or(0, |entries| {
            entries
                .flatten()
                .map(|e| {
                    if e.path().is_dir() {
                        count_files(&e.path())
                    } else {
                        1
                    }
                })
                .sum()
        })
    }

    fn replica_objects(replicas: &Path, id: &str) -> usize {
        count_files(&replicas.join(format!("app/dev/fleet/tenant/{id}")))
    }

    fn tombstones(app: &App) -> i64 {
        #[derive(QueryableByName)]
        struct Count {
            #[diesel(sql_type = diesel::sql_types::BigInt)]
            n: i64,
        }
        let control = app.dir.parent().unwrap().join("control.db");
        diesel::sql_query("SELECT COUNT(*) AS n FROM _autumn_fleet_tombstones")
            .get_result::<Count>(&mut connect(&control))
            .unwrap()
            .n
    }

    #[test]
    fn fleet_delete_purges_the_replica() {
        let tmp = tempfile::tempdir().unwrap();
        let replicas = tmp.path().join("replicas");
        let app = App::new(&format!(
            "[replication]\nenabled = true\npath = \"{}\"\nprefix = \"app\"\n",
            replicas.display()
        ));
        ship_acme(&app, &replicas);
        assert!(replica_objects(&replicas, "acme") > 0);

        let (_, stderr) = run_ok(&app.dir, &["fleet", "delete", "tenant:acme", "--force"]);
        assert!(stderr.contains("Its replica is purged"), "{stderr}");
        assert_eq!(replica_objects(&replicas, "acme"), 0);
        assert_eq!(tombstones(&app), 0);
    }

    #[test]
    fn fleet_delete_names_why_it_needs_the_replica() {
        let app = App::new(
            "[replication]\nenabled = true\npath = \"replicas\"\n\n\
             [replication.s3]\nbucket = \"b\"\naccess_key_id_env = \"K\"\n\
             secret_access_key_env = \"S\"\n",
        );
        app.provision(&app.fleet(), &["acme"], 1);
        let stderr = run_err(&app.dir, &["fleet", "delete", "tenant:acme", "--force"]);
        assert!(stderr.contains("also removes the replica"), "{stderr}");
        assert!(app.path("acme").is_file(), "nothing was removed");
    }

    #[test]
    fn fleet_delete_keeps_the_replica_for_the_retention_and_restore_brings_it_back() {
        let tmp = tempfile::tempdir().unwrap();
        let replicas = tmp.path().join("replicas");
        let app = App::new(&format!(
            "replica_retention_after_delete = \"1d\"\n\n\
             [replication]\nenabled = true\npath = \"{}\"\nprefix = \"app\"\n",
            replicas.display()
        ));
        ship_acme(&app, &replicas);

        let (_, stderr) = run_ok(&app.dir, &["fleet", "delete", "tenant:acme", "--force"]);
        assert!(stderr.contains("Its replica is kept until"), "{stderr}");
        assert!(replica_objects(&replicas, "acme") > 0);
        assert_eq!(tombstones(&app), 1);

        run_ok(&app.dir, &["fleet", "restore", "tenant:acme", "--force"]);
        assert_eq!(count_notes(&app.path("acme")), 1);
        assert_eq!(tombstones(&app), 0, "a restore drops the tombstone");
        assert!(
            !replicas
                .join("app/dev/fleet/tenant/acme/tombstone")
                .exists(),
            "a restore removes the marker"
        );
    }

    #[test]
    fn fleet_restore_refuses_a_database_open_elsewhere() {
        let tmp = tempfile::tempdir().unwrap();
        let replicas = tmp.path().join("replicas");
        let app = App::new(&format!(
            "[replication]\nenabled = true\npath = \"{}\"\nprefix = \"app\"\n",
            replicas.display()
        ));
        let (fleet, _) = replicated_fleet(&app, &replicas);
        runtime().block_on(async {
            fleet
                .provision(&fleet.key_for("acme").unwrap())
                .await
                .unwrap();
            fleet.close_all().await;
        });
        let path = app.path("acme");
        let mut live = connect(&path);
        live.batch_execute("SELECT 1 FROM notes").unwrap();

        let stderr = run_err(&app.dir, &["fleet", "restore", "tenant:acme", "--force"]);
        assert!(stderr.contains("open in another process"), "{stderr}");

        drop(live);
        run_ok(&app.dir, &["fleet", "restore", "tenant:acme", "--force"]);
    }

    #[test]
    fn fleet_restore_refuses_two_replica_destinations() {
        for enabled in [true, false] {
            let app = App::new(&format!(
                "[replication]\nenabled = {enabled}\npath = \"replicas\"\n\n\
                 [replication.s3]\nbucket = \"b\"\naccess_key_id_env = \"K\"\n\
                 secret_access_key_env = \"S\"\n"
            ));
            app.provision(&app.fleet(), &["acme"], 1);
            let stderr = run_err(&app.dir, &["fleet", "restore", "tenant:acme", "--force"]);
            assert!(
                stderr.contains("both `s3` and `path`"),
                "{enabled}: {stderr}"
            );
            assert_eq!(count_notes(&app.path("acme")), 1, "nothing was restored");
        }
    }

    #[test]
    fn fleet_restore_needs_replication() {
        let app = App::new("");
        app.provision(&app.fleet(), &["acme"], 1);
        let stderr = run_err(&app.dir, &["fleet", "restore", "tenant:acme", "--force"]);
        assert!(stderr.contains("[replication]"), "{stderr}");
        assert_eq!(count_notes(&app.path("acme")), 1);
    }

    /// Back up `acme` with the CLI to `<app>/acme-backup.db`.
    fn cli_backup(app: &App) -> PathBuf {
        let backup = app.dir.join("acme-backup.db");
        run_ok(
            &app.dir,
            &["fleet", "backup", "tenant:acme", backup.to_str().unwrap()],
        );
        backup
    }

    #[test]
    fn fleet_restore_from_a_file_puts_the_backup_back() {
        let app = App::new("");
        app.provision(&app.fleet(), &["acme"], 2);
        let backup = cli_backup(&app);
        let src = backup.to_str().unwrap();
        let path = app.path("acme");
        exec(&path, "INSERT INTO notes VALUES ('later')");

        // Destructive: needs --force.
        let stderr = run_err(
            &app.dir,
            &["fleet", "restore", "tenant:acme", "--from", src],
        );
        assert!(stderr.contains("--force"), "{stderr}");
        assert_eq!(count_notes(&path), 3, "nothing was restored");

        let (_, stderr) = run_ok(
            &app.dir,
            &["fleet", "restore", "tenant:acme", "--from", src, "--force"],
        );
        assert!(stderr.contains("Restored tenant:acme"), "{stderr}");
        assert_eq!(count_notes(&path), 2);
        assert!(backup.is_file(), "the source stays");

        // Another key: refused unless --allow-rekey.
        let stderr = run_err(
            &app.dir,
            &[
                "fleet",
                "restore",
                "tenant:globex",
                "--from",
                src,
                "--force",
            ],
        );
        assert!(stderr.contains("tenant:acme"), "{stderr}");
        assert!(stderr.contains("--allow-rekey"), "{stderr}");
        assert!(!app.path("globex").exists(), "nothing is published");
        let (_, stderr) = run_ok(
            &app.dir,
            &[
                "fleet",
                "restore",
                "tenant:globex",
                "--from",
                src,
                "--allow-rekey",
                "--force",
            ],
        );
        assert!(stderr.contains("now records tenant:globex"), "{stderr}");
        assert!(stderr.contains("created the file"), "{stderr}");
        assert_eq!(count_notes(&app.path("globex")), 2);

        // A bad file: refused, and the live database stays.
        let junk = app.dir.join("junk.db");
        std::fs::write(&junk, b"not a database, not at all, no").unwrap();
        let stderr = run_err(
            &app.dir,
            &[
                "fleet",
                "restore",
                "tenant:acme",
                "--from",
                junk.to_str().unwrap(),
                "--force",
            ],
        );
        assert!(stderr.contains("Nothing was restored"), "{stderr}");
        assert_eq!(count_notes(&path), 2);
        let stderr = run_err(
            &app.dir,
            &[
                "fleet",
                "restore",
                "tenant:acme",
                "--from",
                "absent.db",
                "--force",
            ],
        );
        assert!(stderr.contains("is not a file"), "{stderr}");
    }

    /// Another user could swap the file in a shared directory.
    #[cfg(unix)]
    #[test]
    fn fleet_restore_from_a_file_refuses_a_shared_directory_and_a_symlink() {
        use std::os::unix::fs::PermissionsExt as _;
        let app = App::new("");
        app.provision(&app.fleet(), &["acme"], 1);
        let backup = cli_backup(&app);
        exec(&app.path("acme"), "INSERT INTO notes VALUES ('later')");

        let shared = app.dir.join("shared");
        std::fs::create_dir(&shared).unwrap();
        let in_shared = shared.join("acme.db");
        std::fs::copy(&backup, &in_shared).unwrap();
        std::fs::set_permissions(&shared, std::fs::Permissions::from_mode(0o777)).unwrap();
        let stderr = run_err(
            &app.dir,
            &[
                "fleet",
                "restore",
                "tenant:acme",
                "--from",
                in_shared.to_str().unwrap(),
                "--force",
            ],
        );
        assert!(stderr.contains("writable by other users"), "{stderr}");

        let link = app.dir.join("link.db");
        std::os::unix::fs::symlink(&backup, &link).unwrap();
        let stderr = run_err(
            &app.dir,
            &[
                "fleet",
                "restore",
                "tenant:acme",
                "--from",
                link.to_str().unwrap(),
                "--force",
            ],
        );
        assert!(stderr.contains("is not a file"), "{stderr}");
        assert_eq!(count_notes(&app.path("acme")), 2, "nothing was restored");
    }

    #[test]
    fn fleet_restore_from_a_file_refuses_a_fleet_with_ownership() {
        let app = App::new("[database.fleet.ownership]\nowner = \"host-a\"\n");
        app.provision(&app.fleet(), &["acme"], 1);
        let backup = cli_backup(&app);
        exec(&app.path("acme"), "INSERT INTO notes VALUES ('later')");
        let stderr = run_err(
            &app.dir,
            &[
                "fleet",
                "restore",
                "tenant:acme",
                "--from",
                backup.to_str().unwrap(),
                "--force",
            ],
        );
        assert!(
            stderr.contains("DatabaseFleet::restore_from_file"),
            "{stderr}"
        );
        assert_eq!(count_notes(&app.path("acme")), 2);
    }

    #[test]
    fn fleet_restore_from_a_file_ships_a_new_base_snapshot() {
        let tmp = tempfile::tempdir().unwrap();
        let replicas = tmp.path().join("replicas");
        let app = App::new(&format!(
            "[replication]\nenabled = true\npath = \"{}\"\nprefix = \"app\"\n",
            replicas.display()
        ));
        ship_acme(&app, &replicas);
        let backup = cli_backup(&app);
        // The replica gets a row the backup does not have.
        let (fleet, _) = replicated_fleet(&app, &replicas);
        runtime().block_on(async {
            let db = fleet.open(&fleet.key_for("acme").unwrap()).await.unwrap();
            exec(db.path(), "INSERT INTO notes VALUES ('later')");
            drop(db);
            fleet.close_all().await;
        });
        let path = app.path("acme");
        assert_eq!(count_notes(&path), 2);

        let (_, stderr) = run_ok(
            &app.dir,
            &[
                "fleet",
                "restore",
                "tenant:acme",
                "--from",
                backup.to_str().unwrap(),
                "--force",
            ],
        );
        assert!(stderr.contains("base snapshot"), "{stderr}");
        assert_eq!(count_notes(&path), 1);

        // A replica restore now finds the restored data, not the old row.
        run_ok(&app.dir, &["fleet", "restore", "tenant:acme", "--force"]);
        assert_eq!(count_notes(&path), 1);
    }

    #[test]
    fn fleet_restore_from_a_file_of_a_deleted_key_needs_clear_tombstone() {
        let tmp = tempfile::tempdir().unwrap();
        let replicas = tmp.path().join("replicas");
        let app = App::new(&format!(
            "replica_retention_after_delete = \"1d\"\n\n\
             [replication]\nenabled = true\npath = \"{}\"\nprefix = \"app\"\n",
            replicas.display()
        ));
        ship_acme(&app, &replicas);
        let backup = cli_backup(&app);
        let src = backup.to_str().unwrap();
        run_ok(&app.dir, &["fleet", "delete", "tenant:acme", "--force"]);
        assert_eq!(tombstones(&app), 1);

        let stderr = run_err(
            &app.dir,
            &["fleet", "restore", "tenant:acme", "--from", src, "--force"],
        );
        assert!(stderr.contains("--clear-tombstone"), "{stderr}");
        assert!(!app.path("acme").exists());
        assert_eq!(tombstones(&app), 1);

        let (_, stderr) = run_ok(
            &app.dir,
            &[
                "fleet",
                "restore",
                "tenant:acme",
                "--from",
                src,
                "--clear-tombstone",
                "--force",
            ],
        );
        assert!(
            stderr.contains("tombstone and the old replica are gone"),
            "{stderr}"
        );
        assert_eq!(count_notes(&app.path("acme")), 1);
        assert_eq!(tombstones(&app), 0);
    }

    /// Ship `tenants` (id, notes) to `replicas`, then close the fleet.
    fn ship(app: &App, replicas: &Path, tenants: &[(&str, usize)]) {
        let (fleet, _) = replicated_fleet(app, replicas);
        runtime().block_on(async {
            for (tenant, rows) in tenants {
                let key = fleet.key_for(tenant).unwrap();
                let db = fleet.provision(&key).await.unwrap();
                for n in 0..*rows {
                    exec(
                        db.path(),
                        &format!("INSERT INTO notes VALUES ('{tenant} {n}')"),
                    );
                }
            }
            fleet.close_all().await;
        });
    }

    /// `fleet lake`, `fleet restore` and `fleet delete` use the keys of
    /// `replica_key`.
    #[test]
    fn fleet_commands_use_the_replica_key() {
        let tmp = tempfile::tempdir().unwrap();
        let replicas = tmp.path().join("replicas");
        let app = lake_app(&replicas, "replica_key = \"{base}/tenants/{tenant}\"\n\n");
        let (fleet, _) = replicated_fleet_keyed(&app, &replicas, Some("{base}/tenants/{tenant}"));
        runtime().block_on(async {
            let key = fleet.key_for("acme").unwrap();
            let db = fleet.provision(&key).await.unwrap();
            exec(db.path(), "INSERT INTO notes VALUES ('offsite')");
            drop(db);
            fleet.close_all().await;
        });
        drop(fleet);
        assert!(count_files(&replicas.join("app/dev/tenants/acme")) > 0);
        assert_eq!(count_files(&replicas.join("app/dev/fleet")), 0);

        std::fs::write(app.dir.join("q.sql"), PER_TENANT).unwrap();
        let (stdout, stderr) = run_ok(&app.dir, &["fleet", "lake", "q.sql", "--markers-only"]);
        assert_eq!(stdout, "tenant,n\nacme,1\n");
        assert!(stderr.contains("prefix: app/dev/tenants/"), "{stderr}");

        std::fs::remove_dir_all(app.root()).unwrap();
        std::fs::create_dir(app.root()).unwrap();
        let (_, stderr) = run_ok(&app.dir, &["fleet", "restore", "tenant:acme", "--force"]);
        assert!(stderr.contains("prefix: app/dev/tenants/acme"), "{stderr}");
        assert_eq!(count_notes(&app.path("acme")), 1);

        let stderr = run_err(&app.dir, &["fleet", "restore", "tenant:globex", "--force"]);
        assert!(
            stderr.contains("tenant:globex has no replica under app/dev/tenants/globex"),
            "{stderr}"
        );

        run_ok(&app.dir, &["fleet", "delete", "tenant:acme", "--force"]);
        assert_eq!(count_files(&replicas.join("app/dev/tenants/acme")), 0);
    }

    /// Ships one row for `tenant:acme`. Then it deletes the fleet root and
    /// makes it again, empty.
    fn ship_acme_and_lose_the_volume(app: &App, replicas: &Path, template: Option<&str>) {
        let (fleet, _) = replicated_fleet_keyed(app, replicas, template);
        runtime().block_on(async {
            let key = fleet.key_for("acme").unwrap();
            let db = fleet.provision(&key).await.unwrap();
            exec(db.path(), "INSERT INTO notes VALUES ('offsite')");
            drop(db);
            fleet.close_all().await;
        });
        drop(fleet);
        std::fs::remove_dir_all(app.root()).unwrap();
        std::fs::create_dir(app.root()).unwrap();
    }

    /// #3918: a deep tree that another writer put in the replica
    /// directory does not stop `fleet restore`.
    #[test]
    fn fleet_restore_ignores_a_deep_sibling_tree() {
        let tmp = tempfile::tempdir().unwrap();
        let replicas = tmp.path().join("replicas");
        let app = lake_app(&replicas, "");
        ship_acme_and_lose_the_volume(&app, &replicas, None);
        let mut deep = replicas.join("other");
        for i in 0..16 {
            deep = deep.join(format!("d{i}"));
        }
        std::fs::create_dir_all(&deep).unwrap();
        std::fs::write(deep.join("f"), b"x").unwrap();

        run_ok(&app.dir, &["fleet", "restore", "tenant:acme", "--force"]);
        assert_eq!(count_notes(&app.path("acme")), 1);
    }

    /// #3918: a deep `replica_key` restores.
    #[test]
    fn fleet_restore_reads_a_deep_replica_key() {
        const DEEP: &str = "{base}/a/b/c/d/e/f/g/h/i/j/k/l/{tenant}";
        let tmp = tempfile::tempdir().unwrap();
        let replicas = tmp.path().join("replicas");
        let app = lake_app(&replicas, &format!("replica_key = \"{DEEP}\"\n\n"));
        ship_acme_and_lose_the_volume(&app, &replicas, Some(DEEP));
        assert!(count_files(&replicas.join("app/dev/a/b/c/d/e/f/g/h/i/j/k/l/acme")) > 0);

        let (_, stderr) = run_ok(&app.dir, &["fleet", "restore", "tenant:acme", "--force"]);
        assert!(
            stderr.contains("prefix: app/dev/a/b/c/d/e/f/g/h/i/j/k/l/acme"),
            "{stderr}"
        );
        assert_eq!(count_notes(&app.path("acme")), 1);
    }

    fn lake_app(replicas: &Path, extra: &str) -> App {
        App::new(&format!(
            "{extra}[replication]\nenabled = true\npath = \"{}\"\nprefix = \"app\"\n",
            replicas.display()
        ))
    }

    const PER_TENANT: &str =
        "SELECT _autumn_tenant AS tenant, COUNT(*) AS n FROM notes GROUP BY 1 ORDER BY 1;\n";

    #[test]
    fn fleet_lake_runs_sql_over_the_replicas_with_no_volume() {
        let tmp = tempfile::tempdir().unwrap();
        let replicas = tmp.path().join("replicas");
        let app = lake_app(&replicas, "");
        ship(
            &app,
            &replicas,
            &[("acme", 2), ("globex", 1), ("initech", 3)],
        );
        std::fs::remove_dir_all(app.root()).unwrap();
        std::fs::write(app.dir.join("q.sql"), PER_TENANT).unwrap();

        // No control database on this host: the operator must accept
        // marker-only tombstones by name.
        let stderr = run_err(&app.dir, &["fleet", "lake", "q.sql"]);
        assert!(stderr.contains("--markers-only"), "{stderr}");

        let (stdout, stderr) = run_ok(&app.dir, &["fleet", "lake", "q.sql", "--markers-only"]);
        assert_eq!(stdout, "tenant,n\nacme,2\nglobex,1\ninitech,3\n");
        assert!(stderr.contains("3 tenant(s) loaded"), "{stderr}");

        run_ok(
            &app.dir,
            &[
                "fleet",
                "lake",
                "q.sql",
                "--markers-only",
                "--out",
                "out.csv",
                "--concurrency",
                "2",
            ],
        );
        assert_eq!(
            std::fs::read_to_string(app.dir.join("out.csv")).unwrap(),
            "tenant,n\nacme,2\nglobex,1\ninitech,3\n"
        );
        assert!(
            !app.root().exists(),
            "the lake made nothing under the fleet root"
        );

        // Keep the lake for other tools.
        run_ok(
            &app.dir,
            &[
                "fleet",
                "lake",
                "q.sql",
                "--markers-only",
                "--keep",
                "lake.db",
            ],
        );
        let kept = app.dir.join("lake.db");
        #[derive(QueryableByName)]
        struct Count {
            #[diesel(sql_type = diesel::sql_types::BigInt)]
            n: i64,
        }
        let n = diesel::sql_query("SELECT COUNT(*) AS n FROM notes")
            .get_result::<Count>(&mut connect(&kept))
            .unwrap()
            .n;
        assert_eq!(n, 6);
    }

    #[test]
    fn fleet_lake_skips_a_deleted_tenant() {
        let tmp = tempfile::tempdir().unwrap();
        let replicas = tmp.path().join("replicas");
        let app = lake_app(&replicas, "replica_retention_after_delete = \"1d\"\n\n");
        ship(&app, &replicas, &[("acme", 2), ("globex", 1)]);
        run_ok(&app.dir, &["fleet", "delete", "tenant:globex", "--force"]);
        assert!(
            replica_objects(&replicas, "globex") > 0,
            "kept for the retention"
        );
        std::fs::write(app.dir.join("q.sql"), PER_TENANT).unwrap();

        // The control database has the tombstone row.
        let (stdout, stderr) = run_ok(&app.dir, &["fleet", "lake", "q.sql"]);
        assert_eq!(stdout, "tenant,n\nacme,2\n");
        assert!(stderr.contains("1 deleted"), "{stderr}");
    }

    #[test]
    fn fleet_lake_refuses_a_write_and_needs_replication() {
        let tmp = tempfile::tempdir().unwrap();
        let replicas = tmp.path().join("replicas");
        let app = lake_app(&replicas, "");
        ship(&app, &replicas, &[("acme", 1)]);
        std::fs::write(app.dir.join("q.sql"), "DELETE FROM notes").unwrap();
        let stderr = run_err(&app.dir, &["fleet", "lake", "q.sql", "--markers-only"]);
        assert!(stderr.contains("lake query"), "{stderr}");

        let stderr = run_err(
            &app.dir,
            &["fleet", "lake", "missing.sql", "--markers-only"],
        );
        assert!(stderr.contains("missing.sql"), "{stderr}");

        let app = App::new("");
        std::fs::write(app.dir.join("q.sql"), PER_TENANT).unwrap();
        let stderr = run_err(&app.dir, &["fleet", "lake", "q.sql", "--markers-only"]);
        assert!(stderr.contains("[replication]"), "{stderr}");
    }

    #[test]
    fn fleet_lake_checks_its_outputs_before_the_restore() {
        let tmp = tempfile::tempdir().unwrap();
        let replicas = tmp.path().join("replicas");
        let app = lake_app(&replicas, "");
        ship(&app, &replicas, &[("acme", 1)]);
        std::fs::write(app.dir.join("q.sql"), PER_TENANT).unwrap();
        std::fs::write(app.dir.join("taken.db"), b"x").unwrap();
        let stderr = run_err(
            &app.dir,
            &[
                "fleet",
                "lake",
                "q.sql",
                "--markers-only",
                "--out",
                "out.csv",
                "--keep",
                "taken.db",
            ],
        );
        assert!(stderr.contains("taken.db"), "{stderr}");
        assert!(
            !stderr.contains("tenant(s) loaded"),
            "no restore ran: {stderr}"
        );
        assert!(!app.dir.join("out.csv").exists(), "no CSV is left behind");
    }

    #[test]
    fn fleet_lake_markers_only_does_not_open_the_control_database() {
        let tmp = tempfile::tempdir().unwrap();
        let replicas = tmp.path().join("replicas");
        let app = lake_app(&replicas, "");
        ship(&app, &replicas, &[("acme", 1)]);
        // A control database file that cannot be opened as SQLite.
        std::fs::write(tmp.path().join("control.db"), b"not a database").unwrap();
        std::fs::write(app.dir.join("q.sql"), PER_TENANT).unwrap();
        // Without the flag the lake reads it, and fails.
        let stderr = run_err(&app.dir, &["fleet", "lake", "q.sql"]);
        assert!(stderr.contains("tombstone"), "{stderr}");
        let (stdout, _) = run_ok(&app.dir, &["fleet", "lake", "q.sql", "--markers-only"]);
        assert_eq!(stdout, "tenant,n\nacme,1\n");
        assert_eq!(
            std::fs::read(tmp.path().join("control.db")).unwrap(),
            b"not a database"
        );
    }
}
