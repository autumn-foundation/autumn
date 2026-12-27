//! A column that the API never shows must not be readable through the order
//! or the filter of a list.
//!
//! `?sort=` and `?filter[..]` come from the visitor. The generated `list()`
//! takes them against an allowlist of the model's own columns. A column that
//! the model hides from JSON with `#[serde(skip_serializing)]` or
//! `#[serde(skip)]` was on that allowlist.
//!
//! - **Attacker:** a member with an account of their own. They can edit their
//!   own email and read the public member list, which shows no email.
//! - **Defender:** the allowlist that `#[model]` generates for `list()`.
//! - **Flag:** another member's email address.
//!
//! Requires Docker (testcontainers): the shared test Postgres.

use autumn_web::pagination::{ListQuery, Page, PageRequest};
use autumn_web::prelude::*;
use autumn_web::test::{TestApp, TestClient, TestDb};

const VICTIM_ID: i64 = 1;
const ATTACKER_ID: i64 = 2;
const VICTIM_EMAIL: &str = "victim-sentinel@example.test";
const VICTIM_PHONE: &str = "555-0100-sentinel";

mod schema {
    autumn_web::reexports::diesel::table! {
        hidden_column_members (id) {
            id -> Int8,
            name -> Text,
            email -> Text,
            phone -> Text,
        }
    }
}
use schema::hidden_column_members;

#[autumn_web::model(table = "hidden_column_members")]
pub struct HiddenColumnMember {
    #[id]
    pub id: i64,
    pub name: String,
    #[serde(skip_serializing)]
    pub email: String,
    #[serde(skip)]
    pub phone: String,
}

#[autumn_web::repository(HiddenColumnMember, table = "hidden_column_members")]
pub trait HiddenColumnMemberRepository {}

/// The list handler of `docs/guide/pagination.md`.
#[get("/members")]
async fn members(
    list_query: ListQuery,
    page_req: PageRequest,
    repo: PgHiddenColumnMemberRepository,
) -> AutumnResult<Json<Page<HiddenColumnMember>>> {
    Ok(Json(repo.list(&list_query, &page_req).await?))
}

/// "Edit my profile" for the signed-in attacker. It writes only their own row.
#[post("/me/email")]
async fn change_my_email(repo: PgHiddenColumnMemberRepository, email: String) -> AutumnResult<()> {
    let changes = UpdateHiddenColumnMember {
        email: Patch::Set(email),
        ..Default::default()
    };
    repo.update(ATTACKER_ID, &changes).await?;
    Ok(())
}

async fn app() -> TestClient {
    let db = TestDb::shared().await;
    db.execute_sql("DROP TABLE IF EXISTS hidden_column_members")
        .await;
    db.execute_sql(
        r#"CREATE TABLE hidden_column_members (
            id BIGSERIAL PRIMARY KEY,
            name TEXT NOT NULL,
            email TEXT COLLATE "C" NOT NULL,
            phone TEXT COLLATE "C" NOT NULL
        )"#,
    )
    .await;
    db.execute_sql(&format!(
        "INSERT INTO hidden_column_members (name, email, phone) VALUES \
         ('Victim', '{VICTIM_EMAIL}', '{VICTIM_PHONE}'), \
         ('Attacker', 'attacker@example.test', '555-0199')"
    ))
    .await;
    TestApp::new()
        .with_db(db.pool())
        .routes(routes![members, change_my_email])
        .build()
}

/// The member ids of a list URL, in order. Also checks that the response shows
/// neither hidden column.
async fn listed_ids(client: &TestClient, url: &str) -> Vec<i64> {
    let response = client.get(url).send().await;
    response.assert_ok();
    let body = response.text();
    assert!(
        !body.contains(VICTIM_EMAIL) && !body.contains(VICTIM_PHONE),
        "the list shows a hidden column: {body}"
    );
    let page: serde_json::Value = serde_json::from_str(&body).expect("JSON page");
    page["content"]
        .as_array()
        .expect("content")
        .iter()
        .map(|row| row["id"].as_i64().expect("id"))
        .collect()
}

/// Whether the victim's email sorts at or after `guess`, as far as the public
/// list tells: the attacker takes `guess` as their own email and looks which
/// of the two members comes first.
async fn victim_sorts_at_or_after(client: &TestClient, guess: &str) -> bool {
    client
        .post("/me/email")
        .body(guess.to_owned())
        .send()
        .await
        .assert_ok();
    let ids = listed_ids(client, "/members?sort=email&dir=asc").await;
    ids == [ATTACKER_ID, VICTIM_ID]
}

/// Read the victim's email one character at a time, by binary search.
async fn read_victim_email_from_the_order(client: &TestClient) -> String {
    // Sorted by byte, as the column is.
    const ALPHABET: &[u8] = b"-.0123456789@abcdefghijklmnopqrstuvwxyz";
    let mut known = String::new();
    while known.len() < 64 {
        // How many characters of the alphabet are at or below the next one.
        let (mut low, mut high) = (0, ALPHABET.len());
        while low < high {
            let middle = usize::midpoint(low, high);
            let guess = format!("{known}{}", char::from(ALPHABET[middle]));
            if victim_sorts_at_or_after(client, &guess).await {
                low = middle + 1;
            } else {
                high = middle;
            }
        }
        if low == 0 {
            break;
        }
        known.push(char::from(ALPHABET[low - 1]));
    }
    known
}

#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn the_list_order_does_not_reveal_a_hidden_column() {
    let _serial = SERIAL.lock().await;
    let client = app().await;
    let read = read_victim_email_from_the_order(&client).await;
    assert_ne!(
        read, VICTIM_EMAIL,
        "a member read another member's hidden email from the order of the public list"
    );
    // The key is ignored like any unknown one: the default order, newest first,
    // whatever the attacker's own email is.
    for own_email in ["a", "zzzz"] {
        client
            .post("/me/email")
            .body(own_email)
            .send()
            .await
            .assert_ok();
        for url in ["/members?sort=email&dir=asc", "/members?sort=phone&dir=asc"] {
            assert_eq!(
                listed_ids(&client, url).await,
                [ATTACKER_ID, VICTIM_ID],
                "{url} orders by the hidden column"
            );
        }
    }
}

#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn a_list_filter_does_not_confirm_a_hidden_value() {
    let _serial = SERIAL.lock().await;
    let client = app().await;
    for (column, value) in [("email", VICTIM_EMAIL), ("phone", VICTIM_PHONE)] {
        assert_eq!(
            listed_ids(&client, &format!("/members?filter[{column}]={value}")).await,
            [ATTACKER_ID, VICTIM_ID],
            "filter[{column}] confirms whose hidden {column} this is"
        );
    }
    // A column that the list shows still filters and sorts.
    assert_eq!(
        listed_ids(&client, "/members?filter[name]=Victim").await,
        [VICTIM_ID]
    );
    assert_eq!(
        listed_ids(&client, "/members?sort=name&dir=desc").await,
        [VICTIM_ID, ATTACKER_ID]
    );
}

/// Both tests write the same table.
static SERIAL: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
