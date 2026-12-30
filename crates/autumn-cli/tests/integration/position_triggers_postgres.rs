//! Runs the `position` triggers that `autumn generate` writes against a real
//! Postgres (issue #4300).
//!
//! The text tests in `generate::schema_edit::tests` cannot see how triggers act
//! on a statement that removes several rows. These tests apply the generated
//! migration and check the ranks.
//!
//! ```text
//! cargo test -p autumn-cli --test cli_tests -- --ignored position_triggers_postgres
//! ```

use std::path::Path;
use std::process::Command;

use diesel::connection::SimpleConnection as _;
use diesel::sql_types::{BigInt, Text};
use diesel::{Connection as _, PgConnection, QueryableByName, RunQueryDsl as _, sql_query};
use testcontainers::Container;
use testcontainers::runners::SyncRunner as _;
use testcontainers_modules::postgres::Postgres;

fn run_autumn_ok(dir: &Path, args: &[&str]) {
    let output = Command::new(env!("CARGO_BIN_EXE_autumn"))
        .args(args)
        .current_dir(dir)
        .output()
        .expect("failed to run autumn");
    assert!(
        output.status.success(),
        "autumn {args:?} failed\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );
}

/// The `up.sql` that `autumn generate model Card <fields>` writes.
fn card_migration(fields: &[&str]) -> String {
    let tmp = tempfile::tempdir().expect("tempdir");
    run_autumn_ok(tmp.path(), &["new", "shop"]);
    let project = tmp.path().join("shop");
    let mut args = vec!["generate", "model", "Card"];
    args.extend_from_slice(fields);
    run_autumn_ok(&project, &args);
    let dir = std::fs::read_dir(project.join("migrations"))
        .expect("migrations dir")
        .filter_map(Result::ok)
        .find(|e| e.file_name().to_string_lossy().contains("create_cards"))
        .expect("create_cards migration");
    std::fs::read_to_string(dir.path().join("up.sql")).expect("read up.sql")
}

/// A database with two boards, two epics and the generated `cards` table.
fn cards_db(fields: &[&str]) -> (Container<Postgres>, PgConnection) {
    let container = Postgres::default()
        .start()
        .expect("failed to start Postgres testcontainer — is Docker running?");
    let port = container.get_host_port_ipv4(5432).expect("port");
    let host = container.get_host().expect("host");
    let mut conn = PgConnection::establish(&format!(
        "postgres://postgres:postgres@{host}:{port}/postgres"
    ))
    .expect("connect");
    conn.batch_execute(
        "CREATE TABLE boards (id BIGSERIAL PRIMARY KEY);
         CREATE TABLE epics (id BIGSERIAL PRIMARY KEY);
         INSERT INTO boards DEFAULT VALUES;
         INSERT INTO boards DEFAULT VALUES;
         INSERT INTO epics DEFAULT VALUES;
         INSERT INTO epics DEFAULT VALUES;",
    )
    .expect("parent tables");
    conn.batch_execute(&card_migration(fields))
        .expect("apply the generated migration");
    (container, conn)
}

/// `title=rank` for each row that matches `filter`, in list order.
fn ranks(conn: &mut PgConnection, filter: &str) -> Vec<String> {
    #[derive(QueryableByName)]
    struct Row {
        #[diesel(sql_type = Text)]
        title: String,
        #[diesel(sql_type = BigInt)]
        rank: i64,
    }
    sql_query(format!(
        "SELECT title, rank FROM cards WHERE {filter} ORDER BY rank, id"
    ))
    .load::<Row>(conn)
    .expect("load ranks")
    .into_iter()
    .map(|row| format!("{}={}", row.title, row.rank))
    .collect()
}

// `rank:position{scope:board_id}` is a DSL token, not a format string.
#[allow(clippy::literal_string_with_formatting_args)]
const SCOPED: &[&str] = &[
    "title:String",
    "board:references",
    "epic:references",
    "rank:position{scope:board_id}",
];

#[test]
#[ignore = "requires Docker (testcontainers)"]
fn deleting_several_rows_in_one_statement_leaves_no_gap() {
    let (_container, mut conn) = cards_db(SCOPED);
    let seed = "INSERT INTO cards (title, board_id, epic_id) VALUES
        ('A',1,2), ('B',1,1), ('C',1,1), ('D',1,2), ('E',1,1), ('F',1,2),
        ('V',2,1), ('W',2,2), ('X',2,1), ('Y',2,1), ('Z',2,2);";

    conn.batch_execute(seed).expect("seed");
    conn.batch_execute("DELETE FROM cards WHERE epic_id = 1")
        .expect("delete");
    assert_eq!(ranks(&mut conn, "board_id = 1"), ["A=0", "D=1", "F=2"]);
    assert_eq!(ranks(&mut conn, "board_id = 2"), ["W=0", "Z=1"]);

    // A single row, no row and the last row.
    conn.batch_execute("DELETE FROM cards WHERE title = 'A'")
        .expect("delete one");
    conn.batch_execute("DELETE FROM cards WHERE title = 'none'")
        .expect("delete none");
    conn.batch_execute("DELETE FROM cards WHERE title = 'F'")
        .expect("delete last");
    assert_eq!(ranks(&mut conn, "board_id = 1"), ["D=0"]);

    // `ON DELETE CASCADE` on the foreign key removes the rows in one statement.
    conn.batch_execute(&format!(
        "TRUNCATE cards;
         ALTER TABLE cards ADD CONSTRAINT cards_epic_cascade
             FOREIGN KEY (epic_id) REFERENCES epics(id) ON DELETE CASCADE;
         DO $$ DECLARE c TEXT; BEGIN
             FOR c IN SELECT conname FROM pg_constraint
                 WHERE conrelid = 'cards'::regclass AND contype = 'f'
                   AND confrelid = 'epics'::regclass AND confdeltype <> 'c' LOOP
                 EXECUTE format('ALTER TABLE cards DROP CONSTRAINT %I', c);
             END LOOP;
         END $$;
         {seed}
         DELETE FROM epics WHERE id = 1;"
    ))
    .expect("cascade");
    assert_eq!(ranks(&mut conn, "board_id = 1"), ["A=0", "D=1", "F=2"]);
    assert_eq!(ranks(&mut conn, "board_id = 2"), ["W=0", "Z=1"]);

    // The other triggers still agree with the new ranks.
    conn.batch_execute(
        "INSERT INTO cards (title, board_id, epic_id) VALUES ('N',1,2);
         UPDATE cards SET board_id = 2 WHERE title = 'A';",
    )
    .expect("insert and move");
    assert_eq!(ranks(&mut conn, "board_id = 1"), ["D=0", "F=1", "N=2"]);
    assert_eq!(ranks(&mut conn, "board_id = 2"), ["W=0", "Z=1", "A=2"]);
}

#[test]
#[ignore = "requires Docker (testcontainers)"]
fn deleting_several_rows_of_an_unscoped_list_leaves_no_gap() {
    let (_container, mut conn) = cards_db(&["title:String", "rank:position"]);
    conn.batch_execute(
        "INSERT INTO cards (title) VALUES ('A'), ('B'), ('C'), ('D'), ('E');
         DELETE FROM cards WHERE title IN ('A', 'C', 'D');",
    )
    .expect("delete");
    assert_eq!(ranks(&mut conn, "TRUE"), ["B=0", "E=1"]);
}

#[test]
#[ignore = "requires Docker (testcontainers)"]
fn soft_deleting_and_purging_several_rows_leaves_no_gap() {
    let mut fields = SCOPED.to_vec();
    fields.push("--soft-delete");
    let (_container, mut conn) = cards_db(&fields);
    conn.batch_execute(
        "INSERT INTO cards (title, board_id, epic_id) VALUES
            ('A',1,2), ('B',1,1), ('C',1,1), ('D',1,2), ('E',1,1), ('F',1,2), ('X',2,1), ('Y',2,2);
         UPDATE cards SET deleted_at = NOW() WHERE epic_id = 1;",
    )
    .expect("soft delete");
    let live = |board: i64| format!("board_id = {board} AND deleted_at IS NULL");
    assert_eq!(ranks(&mut conn, &live(1)), ["A=0", "D=1", "F=2"]);
    assert_eq!(ranks(&mut conn, &live(2)), ["Y=0"]);

    // A purge removes rows that already left the list. An edit of a row that
    // stays deleted, or stays live, is not a removal.
    conn.batch_execute(
        "UPDATE cards SET title = title;
         DELETE FROM cards WHERE title IN ('B', 'C');",
    )
    .expect("purge");
    assert_eq!(ranks(&mut conn, &live(1)), ["A=0", "D=1", "F=2"]);

    // One statement that purges a deleted row and deletes a live one.
    conn.batch_execute("DELETE FROM cards WHERE title IN ('X', 'A', 'D')")
        .expect("mixed delete");
    assert_eq!(ranks(&mut conn, &live(1)), ["F=0"]);

    conn.batch_execute("UPDATE cards SET deleted_at = NULL WHERE title = 'E'")
        .expect("restore");
    assert_eq!(ranks(&mut conn, &live(1)), ["F=0", "E=1"]);

    // The triggers fire in table order. Here that is the reverse of the list.
    conn.batch_execute(
        "TRUNCATE cards;
         INSERT INTO cards (title, board_id, epic_id) VALUES
            ('A',1,2), ('B',1,1), ('C',1,2), ('D',1,1), ('E',1,1), ('F',1,2);
         UPDATE cards SET rank = 5 - rank;
         UPDATE cards SET deleted_at = NOW() WHERE epic_id = 1;",
    )
    .expect("soft delete a reversed list");
    assert_eq!(ranks(&mut conn, &live(1)), ["F=0", "C=1", "A=2"]);
}
