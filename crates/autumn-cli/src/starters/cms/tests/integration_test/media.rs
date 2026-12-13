//! Full-flow tests (need Docker): uploads and media.

use crate::support::*;

/// A restore keeps each file with its uploader.
///
/// The export carried no uploader identity, so every restored attachment
/// belonged to whoever ran the import — and `delete_attachment` lets an Author
/// remove only files whose `uploader_id` is theirs, so each Author lost control
/// of their own uploads in the workflow that is supposed to put the site back.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn a_restore_keeps_each_file_with_its_uploader() {
    let client = db_client().await;
    let cookie = register(&client, "owner").await;
    create_post(&client, &cookie, "Illustrated", "Body.", "publish").await;
    let _second = register(&client, "photographer").await;

    let uploader_id: i64 = {
        use diesel::prelude::*;
        use diesel_async::RunQueryDsl;
        let mut conn = TestDb::shared().await.pool().get().await.expect("conn");
        RunQueryDsl::first(
            {{crate_name}}::schema::users::table
                .filter({{crate_name}}::schema::users::username.eq("photographer"))
                .select({{crate_name}}::schema::users::id),
            &mut conn,
        )
        .await
        .expect("the account")
    };
    try_execute(
        TestDb::shared().await,
        &format!(
            "INSERT INTO attachments (title, slug, mime_type, byte_size, alt_text, caption,
                                      uploader_id)
             VALUES ('Their Photo', 'their-photo', 'image/png', 1, '', '', {uploader_id})"
        ),
    )
    .await
    .expect("seed the upload");

    // Back as the administrator: registering the second account rotated the
    // session, so the cookie captured before it is signed out.
    let cookie = sign_in(&client, "owner").await;
    let payload = client
        .get("/admin/tools/export")
        .header("cookie", &cookie)
        .send()
        .await
        .assert_ok()
        .text();
    assert!(
        payload.contains("photographer"),
        "the uploader travels:\n{payload}"
    );

    // Restore into a site where both accounts exist, the importer being the
    // administrator.
    let fresh = db_client().await;
    let _admin = register(&fresh, "owner").await;
    let _second = register(&fresh, "photographer").await;
    let cookie = sign_in(&fresh, "owner").await;
    import_export(&fresh, &cookie, &payload).await.assert_ok();

    let (owner_of_file, photographer): (Option<i64>, i64) = {
        use diesel::prelude::*;
        use diesel_async::RunQueryDsl;
        let mut conn = TestDb::shared().await.pool().get().await.expect("conn");
        let owner_of_file = RunQueryDsl::first(
            {{crate_name}}::schema::attachments::table
                .filter({{crate_name}}::schema::attachments::slug.eq("their-photo"))
                .select({{crate_name}}::schema::attachments::uploader_id),
            &mut conn,
        )
        .await
        .expect("the attachment");
        let photographer = RunQueryDsl::first(
            {{crate_name}}::schema::users::table
                .filter({{crate_name}}::schema::users::username.eq("photographer"))
                .select({{crate_name}}::schema::users::id),
            &mut conn,
        )
        .await
        .expect("the account");
        (owner_of_file, photographer)
    };
    assert_eq!(
        owner_of_file,
        Some(photographer),
        "the file comes back belonging to the account that uploaded it, not to \
         whoever ran the import"
    );
}

/// A featured image has to be an image.
///
/// The selector listed every attachment, so an editor could pick a PDF, the
/// save would succeed, and the post would render nothing — the editor said yes
/// and the site said nothing.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn a_featured_image_has_to_be_an_image() {
    let client = db_client().await;
    let cookie = register(&client, "owner").await;
    let id = create_post(&client, &cookie, "Illustrated", "Body.", "publish").await;

    try_execute(
        TestDb::shared().await,
        "INSERT INTO attachments (title, slug, mime_type, byte_size, alt_text, caption)
         VALUES ('Spreadsheet', 'spreadsheet-aaaa', 'text/csv', 1, '', ''),
                ('Picture', 'picture-bbbb', 'image/png', 1, '', '')",
    )
    .await
    .expect("seed the library");

    let ids = async |mime: &'static str| -> i64 {
        use diesel::prelude::*;
        use diesel_async::RunQueryDsl;
        let mut conn = TestDb::shared().await.pool().get().await.expect("conn");
        RunQueryDsl::first(
            {{crate_name}}::schema::attachments::table
                .filter({{crate_name}}::schema::attachments::mime_type.eq(mime))
                .select({{crate_name}}::schema::attachments::id),
            &mut conn,
        )
        .await
        .expect("the attachment")
    };
    let csv = ids("text/csv").await;
    let png = ids("image/png").await;

    // The picker offers the image and not the spreadsheet.
    let editor = client
        .get(&format!("/admin/content/post/{id}"))
        .header("cookie", &cookie)
        .send()
        .await
        .assert_ok()
        .text();
    assert!(editor.contains("Picture"), "an image is offered");
    assert!(
        !editor.contains("Spreadsheet"),
        "and a file the post cannot render is not:\n{editor}"
    );

    // And a crafted submission is refused rather than stored and ignored.
    let refused = client
        .post(&format!("/admin/content/post/{id}"))
        .header("cookie", &cookie)
        .form(
            &edit_form(
                &id,
                &[
                    ("title", "Illustrated"),
                    ("slug", "illustrated"),
                    ("excerpt", ""),
                    ("body", "Body."),
                    ("status", "publish"),
                    ("password", ""),
                    ("taxonomy_names[post_tag]", ""),
                    ("featured_media_id", &csv.to_string()),
                ],
            )
            .await,
        )
        .send()
        .await;
    assert_ne!(refused.status, 303, "a non-image must be refused");

    // The image is accepted.
    client
        .post(&format!("/admin/content/post/{id}"))
        .header("cookie", &cookie)
        .form(
            &edit_form(
                &id,
                &[
                    ("title", "Illustrated"),
                    ("slug", "illustrated"),
                    ("excerpt", ""),
                    ("body", "Body."),
                    ("status", "publish"),
                    ("password", ""),
                    ("taxonomy_names[post_tag]", ""),
                    ("featured_media_id", &png.to_string()),
                ],
            )
            .await,
        )
        .send()
        .await
        .assert_status(303);
}

/// A download keeps the uploaded file's extension.
///
/// `display_title` strips it before it becomes `attachment.title`, and the
/// `Content-Disposition` filename was that title — so clicking View on
/// `report.csv` saved a file called `report`, which the operating system no
/// longer knows what to open.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn a_download_is_named_with_its_extension() {
    let db = TestDb::shared().await;
    let _ = db_client().await;
    let uploads = std::env::temp_dir().join(format!(
        "cms-download-test-{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock")
            .as_nanos()
    ));
    std::fs::create_dir_all(&uploads).expect("create the blob store root");
    let mut config = AutumnConfig::default();
    config.security.csrf.enabled = false;
    config.security.submit_token.enabled = false;
    let store = autumn_web::storage::LocalBlobStore::new(
        "default".to_owned(),
        uploads.clone(),
        "/_blobs".to_owned(),
        std::time::Duration::from_secs(900),
        autumn_web::storage::local::SigningKey::new(b"cms-download-test-key".to_vec()),
        Vec::new(),
    )
    .expect("local blob store");
    let client = TestApp::new()
        .routes(app_routes())
        .config(config)
        .with_db(db.pool())
        .state_initializer(move |state| {
            state.insert_extension::<autumn_web::storage::BlobStoreState>(
                autumn_web::storage::BlobStoreState::new(std::sync::Arc::new(store)),
            );
        })
        .build();
    let cookie = register(&client, "owner").await;

    // `text/csv` is on the allow-list and never renders inline, so this is the
    // forced-download path.
    let boundary = "----cmsdownload";
    let payload = format!(
        "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; \
         filename=\"report.csv\"\r\nContent-Type: text/csv\r\n\r\nid,name\r\n\
         --{boundary}--\r\n"
    );
    client
        .post("/admin/media")
        .header("cookie", &cookie)
        .header(
            "content-type",
            &format!("multipart/form-data; boundary={boundary}"),
        )
        .body(payload)
        .send()
        .await
        .assert_status(303);

    let slug: String = {
        use diesel::prelude::*;
        use diesel_async::RunQueryDsl;
        let mut conn = db.pool().get().await.expect("conn");
        {{crate_name}}::schema::attachments::table
            .select({{crate_name}}::schema::attachments::slug)
            .first(&mut conn)
            .await
            .expect("the attachment")
    };
    assert!(
        slug.ends_with(".csv"),
        "the key keeps the extension: {slug}"
    );

    let served = client.get(&format!("/media/{slug}")).send().await;
    let disposition = served
        .assert_ok()
        .header("content-disposition")
        .expect("a disposition header");
    assert!(
        disposition.contains("attachment"),
        "a csv is a download, not an inline render: {disposition}"
    );
    assert!(
        disposition.contains("report.csv"),
        "the saved file must keep its extension: {disposition}"
    );

    std::fs::remove_dir_all(&uploads).ok();
}

/// A second `file` part is refused rather than orphaning a blob.
///
/// Every `file` field was written to the blob store but only the last got an
/// attachment row, so the earlier objects were unreachable from the media
/// library and undeletable through the UI — repeatable, so an Author could
/// consume storage indefinitely.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn a_second_file_part_is_refused() {
    // This is the one test that needs a blob store, so it builds its own app
    // rather than making every other test carry one.
    let db = TestDb::shared().await;
    let _ = db_client().await; // migrate + truncate through the shared path
    // A plain temp directory rather than a `tempfile` dev-dependency: the
    // starter ships its own `Cargo.toml.tmpl`, so a new dev-dependency here
    // would have to be added there too or the scaffolded project would not
    // build its tests.
    let uploads = std::env::temp_dir().join(format!(
        "cms-upload-test-{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock")
            .as_nanos()
    ));
    std::fs::create_dir_all(&uploads).expect("create the blob store root");
    let mut config = AutumnConfig::default();
    config.security.csrf.enabled = false;
    config.security.submit_token.enabled = false;
    // `TestApp` does not run the storage preflight that `App::run` does, so the
    // store is mounted onto the state directly.
    let store = autumn_web::storage::LocalBlobStore::new(
        "default".to_owned(),
        uploads.clone(),
        "/_blobs".to_owned(),
        std::time::Duration::from_secs(900),
        autumn_web::storage::local::SigningKey::new(b"cms-upload-test-key".to_vec()),
        Vec::new(),
    )
    .expect("local blob store");
    let client = TestApp::new()
        .routes(app_routes())
        .config(config)
        .with_db(db.pool())
        .state_initializer(move |state| {
            state.insert_extension::<autumn_web::storage::BlobStoreState>(
                autumn_web::storage::BlobStoreState::new(std::sync::Arc::new(store)),
            );
        })
        .build();
    let cookie = register(&client, "owner").await;

    let boundary = "----cmsboundary";
    let part = |name: &str, body: &str| {
        format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; \
             filename=\"{name}\"\r\nContent-Type: text/plain\r\n\r\n{body}\r\n"
        )
    };
    let payload = format!(
        "{}{}--{boundary}--\r\n",
        part("one.txt", "first"),
        part("two.txt", "second")
    );

    let refused = client
        .post("/admin/media")
        .header("cookie", &cookie)
        .header(
            "content-type",
            &format!("multipart/form-data; boundary={boundary}"),
        )
        .body(payload)
        .send()
        .await;
    assert_eq!(
        refused.status,
        422,
        "a second file part must be refused: {}",
        refused.text()
    );

    // Nothing was recorded, so nothing was stored under a row-less key either.
    let library = client
        .get("/admin/media")
        .header("cookie", &cookie)
        .send()
        .await
        .assert_ok()
        .text();
    assert!(!library.contains("one.txt"));
    assert!(!library.contains("two.txt"));
}

/// A long filename does not leave a blob with no attachment row.
///
/// The derived title exceeded the model's 300-character limit, so the row was
/// refused *after* the bytes were already stored — an object invisible in the
/// media library and impossible to delete through it.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn a_very_long_filename_still_uploads() {
    let db = TestDb::shared().await;
    let _ = db_client().await;
    let uploads = std::env::temp_dir().join(format!(
        "cms-longname-test-{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock")
            .as_nanos()
    ));
    std::fs::create_dir_all(&uploads).expect("create the blob store root");
    let mut config = AutumnConfig::default();
    config.security.csrf.enabled = false;
    config.security.submit_token.enabled = false;
    let store = autumn_web::storage::LocalBlobStore::new(
        "default".to_owned(),
        uploads.clone(),
        "/_blobs".to_owned(),
        std::time::Duration::from_secs(900),
        autumn_web::storage::local::SigningKey::new(b"cms-upload-test-key".to_vec()),
        Vec::new(),
    )
    .expect("local blob store");
    let client = TestApp::new()
        .routes(app_routes())
        .config(config)
        .with_db(db.pool())
        .state_initializer(move |state| {
            state.insert_extension::<autumn_web::storage::BlobStoreState>(
                autumn_web::storage::BlobStoreState::new(std::sync::Arc::new(store)),
            );
        })
        .build();
    let cookie = register(&client, "owner").await;

    let long_name = format!("{}.txt", "a".repeat(500));
    let boundary = "----cmsboundary";
    let payload = format!(
        "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; \
         filename=\"{long_name}\"\r\nContent-Type: text/plain\r\n\r\nhello\r\n--{boundary}--\r\n"
    );

    let resp = client
        .post("/admin/media")
        .header("cookie", &cookie)
        .header(
            "content-type",
            &format!("multipart/form-data; boundary={boundary}"),
        )
        .body(payload)
        .send()
        .await;
    assert_eq!(
        resp.status,
        303,
        "a long filename is a valid upload: {}",
        resp.text()
    );

    // It is in the library, so it can be deleted through the UI.
    client
        .get("/admin/media")
        .header("cookie", &cookie)
        .send()
        .await
        .assert_ok()
        .assert_body_contains("aaaa");
}

/// A rejected duplicate upload leaves no blob behind.
///
/// The first `file` part is already persisted when the second is refused, so
/// the early return leaked a whole object — repeatable, and an Author could
/// send a 16 MB first part in a loop to consume storage with files the media
/// library cannot show or delete.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn a_rejected_duplicate_upload_leaves_no_orphaned_blob() {
    let db = TestDb::shared().await;
    let _ = db_client().await;
    let uploads = std::env::temp_dir().join(format!(
        "cms-orphan-test-{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock")
            .as_nanos()
    ));
    std::fs::create_dir_all(&uploads).expect("create the blob store root");
    let mut config = AutumnConfig::default();
    config.security.csrf.enabled = false;
    config.security.submit_token.enabled = false;
    let store = autumn_web::storage::LocalBlobStore::new(
        "default".to_owned(),
        uploads.clone(),
        "/_blobs".to_owned(),
        std::time::Duration::from_secs(900),
        autumn_web::storage::local::SigningKey::new(b"cms-upload-test-key".to_vec()),
        Vec::new(),
    )
    .expect("local blob store");
    let client = TestApp::new()
        .routes(app_routes())
        .config(config)
        .with_db(db.pool())
        .state_initializer(move |state| {
            state.insert_extension::<autumn_web::storage::BlobStoreState>(
                autumn_web::storage::BlobStoreState::new(std::sync::Arc::new(store)),
            );
        })
        .build();
    let cookie = register(&client, "owner").await;

    let boundary = "----cmsboundary";
    let part = |name: &str, body: &str| {
        format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; \
             filename=\"{name}\"\r\nContent-Type: text/plain\r\n\r\n{body}\r\n"
        )
    };
    let payload = format!(
        "{}{}--{boundary}--\r\n",
        part("first.txt", "the first payload"),
        part("second.txt", "the second payload")
    );

    client
        .post("/admin/media")
        .header("cookie", &cookie)
        .header(
            "content-type",
            &format!("multipart/form-data; boundary={boundary}"),
        )
        .body(payload)
        .send()
        .await
        .assert_status(422);

    // The cleanup is spawned, so give it a moment to land, then assert the
    // store is empty — no attachment row exists, so any file here is orphaned.
    for _ in 0..50 {
        if count_files(&uploads) == 0 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert_eq!(
        count_files(&uploads),
        0,
        "the first part's blob must not survive the rejection"
    );
}

/// The media library is paginated in SQL, not loaded whole and sorted in Rust.
///
/// Every Author holds `UploadFiles`, so this table grows without any single
/// upload being invalid; the screen used to manage uploads was the one that
/// became unusable first.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn the_media_library_is_paginated() {
    let client = db_client().await;
    let cookie = register(&client, "owner").await;

    // 50 rows, newest first by `created_at`: `File 001` is the most recent.
    try_execute(
        TestDb::shared().await,
        "INSERT INTO attachments (title, slug, mime_type, byte_size, created_at)
         SELECT 'File ' || lpad(g::text, 3, '0'),
                'file-' || lpad(g::text, 3, '0'),
                'application/pdf',
                1024,
                NOW() - (g || ' minutes')::interval
         FROM generate_series(1, 50) AS g",
    )
    .await
    .expect("seed the library");

    let first = client
        .get("/admin/media")
        .header("cookie", &cookie)
        .send()
        .await;
    first.assert_ok();
    let first = first.text();
    assert!(first.contains("File 001"), "the newest row leads page one");
    assert!(first.contains("File 048"), "page one holds a full page");
    assert!(
        !first.contains("File 049"),
        "page one must stop at the page size rather than render the whole table"
    );
    assert!(
        first.contains("Page 1 of 2"),
        "the pager states where it is"
    );

    let second = client
        .get("/admin/media?page=2")
        .header("cookie", &cookie)
        .send()
        .await;
    second.assert_ok();
    let second = second.text();
    assert!(
        second.contains("File 049") && second.contains("File 050"),
        "the tail is reachable"
    );
    assert!(
        !second.contains("File 001"),
        "page two must not repeat page one"
    );
}

/// The featured-image picker is bounded, and keeps the current selection.
///
/// Paginating `/admin/media` did nothing for this control: opening any
/// thumbnail-capable editor still rendered every attachment as an `<option>`.
/// Bounding it introduces its own hazard — a selection older than the bound
/// would fall out of the select, and saving the form unchanged would clear it —
/// so the current value is added back explicitly.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn the_featured_media_picker_is_bounded_and_keeps_its_selection() {
    let client = db_client().await;
    let cookie = register(&client, "owner").await;
    let post_id = create_post(&client, &cookie, "Illustrated", "Body.", "draft").await;

    // 150 uploads. `Shot 001` is the newest; `Shot 150` is far past the bound.
    try_execute(
        TestDb::shared().await,
        "INSERT INTO attachments (title, slug, mime_type, byte_size, created_at)
         SELECT 'Shot ' || lpad(g::text, 3, '0'),
                'shot-' || lpad(g::text, 3, '0'),
                'image/png',
                1024,
                NOW() - (g || ' minutes')::interval
         FROM generate_series(1, 150) AS g",
    )
    .await
    .expect("seed the library");

    let editor = client
        .get(&format!("/admin/content/post/{post_id}"))
        .header("cookie", &cookie)
        .send()
        .await;
    editor.assert_ok();
    let editor = editor.text();
    assert!(
        editor.contains("Shot 001"),
        "the newest uploads are offered"
    );
    assert!(
        !editor.contains("Shot 150"),
        "the picker must not render the whole library"
    );
    assert!(
        editor.contains("most recent uploads"),
        "the editor says it is showing a window, rather than implying the \
         library is this small"
    );

    // Now select the oldest one, which is well past the bound.
    let oldest: String = "Shot 150".to_owned();
    try_execute(
        TestDb::shared().await,
        &format!(
            "UPDATE posts SET featured_media_id =
                 (SELECT id FROM attachments WHERE title = '{oldest}')
             WHERE id = {post_id}"
        ),
    )
    .await
    .expect("select the oldest attachment");

    let editor = client
        .get(&format!("/admin/content/post/{post_id}"))
        .header("cookie", &cookie)
        .send()
        .await;
    editor.assert_ok();
    assert!(
        editor.text().contains(&oldest),
        "a selection older than the bound must still be in the select, or \
         saving the form unchanged silently clears it"
    );
}
