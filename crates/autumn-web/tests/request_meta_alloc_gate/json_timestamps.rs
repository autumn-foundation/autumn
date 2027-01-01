//! A JSON response with timestamps does not allocate for each timestamp.
//!
//! A list endpoint writes one or more timestamps for each row, so an
//! allocation for each value grows with the page size.

use autumn_web::extract::Json;
use autumn_web::time::Timestamp;
use autumn_web::time::compat::{serde_autosi, serde_autosi_option};
use axum::response::IntoResponse as _;
use serde::Serialize;

#[derive(Clone, Serialize)]
struct Row {
    id: i64,
    #[serde(with = "serde_autosi")]
    created_at: Timestamp,
    #[serde(with = "serde_autosi_option")]
    deleted_at: Option<Timestamp>,
}

fn rows(count: i64) -> Vec<Row> {
    (0..count)
        .map(|id| Row {
            id,
            created_at: Timestamp::from_microsecond(1_767_139_200_123_456 + id).expect("in range"),
            deleted_at: Some(Timestamp::UNIX_EPOCH),
        })
        .collect()
}

fn blocks_for(count: i64) -> u64 {
    let rows = rows(count);
    allocation_counter::measure(|| {
        std::hint::black_box(Json(rows).into_response());
    })
    .count_total
}

#[test]
fn a_timestamp_in_a_json_response_does_not_allocate() {
    let _ = blocks_for(1);
    let one = blocks_for(1);
    let page = blocks_for(200);
    // The body buffer grows by doubling. 200 rows need fewer than 10 more
    // steps than one row, and 400 timestamps would need 400 blocks.
    assert!(
        page - one <= 10,
        "200 rows took {page} blocks, one row took {one}"
    );
}
