use super::*;

fn route(method: &str, path: &str) -> RouteInfo {
    listed(method, path, "user")
}

fn listed(method: &str, path: &str, source: &str) -> RouteInfo {
    serde_json::from_value(serde_json::json!({
        "method": method,
        "path": path,
        "handler": "handler",
        "source": source,
        "middleware": [],
    }))
    .expect("a route")
}

/// One access-log record in Autumn's JSON format.
fn record(minute: u32, method: &str, route: &str, status: u16) -> String {
    format!(
        r#"{{"timestamp":"2026-12-25T10:{minute:02}:00.5Z","level":"INFO","target":"autumn::access","fields":{{"message":"request served","method":"{method}","route":"{route}","status":{status},"duration_ms":1.5}}}}"#
    )
}

fn read(lines: &[String]) -> AccessLog {
    read_access_log(lines.join("\n").as_bytes()).expect("a readable log")
}

fn requests(usage: &Usage) -> Vec<(&str, &str, u64)> {
    usage
        .used
        .iter()
        .map(|(route, traffic)| (route.method.as_str(), route.path.as_str(), traffic.requests))
        .collect()
}

fn paths(routes: &[RouteInfo]) -> Vec<&str> {
    routes.iter().map(|route| route.path.as_str()).collect()
}

fn gone(usage: &Usage) -> Vec<(&str, &str, u64)> {
    usage
        .gone
        .iter()
        .map(|gone| {
            (
                gone.method.as_str(),
                gone.route.as_str(),
                gone.traffic.requests,
            )
        })
        .collect()
}

#[test]
fn the_join_sorts_routes_into_used_idle_and_gone() {
    let log = read(&[
        record(1, "GET", "/posts/{id}", 200),
        record(5, "GET", "/posts/{id}", 404),
        record(3, "GET", "/posts/{id}", 200),
        record(2, "POST", "/posts", 500),
        record(4, "GET", "/feed.xml", 200),
    ]);
    let usage = join(
        vec![
            route("POST", "/posts"),
            route("GET", "/posts/{id}"),
            route("DELETE", "/posts/{id}"),
        ],
        &log,
        &JoinOptions::default(),
    );
    assert_eq!(
        requests(&usage),
        [("GET", "/posts/{id}", 3), ("POST", "/posts", 1)]
    );
    assert_eq!(
        usage.used[0].1.last,
        Some("2026-12-25T10:05:00.5Z".parse().unwrap())
    );
    assert_eq!(usage.idle.len(), 1);
    assert_eq!(usage.idle[0].method, "DELETE");
    assert_eq!(gone(&usage), [("GET", "/feed.xml", 1)]);
}

#[test]
fn a_route_is_gone_only_when_no_route_takes_its_requests() {
    for (build, logged, served) in [
        ("/posts/{slug}", "/posts/{id}", true),
        ("/posts/{id}", "/posts/new", true),
        ("/{*rest}", "/posts/{id}", true),
        ("/files/{*path}", "/files/{*rest}", true),
        ("/", "/", true),
        ("/posts/new", "/posts/{id}", false),
        ("/files/{path}", "/files/{*path}", false),
        ("/posts/{id}", "/posts", false),
        ("/posts", "/posts/{id}", false),
        ("/posts/{id}", "/posts/", false),
        ("/{*rest}", "/", false),
        ("/img/{id}.png", "/img/{id}", false),
        ("/img/{id}", "/img/{id}.png", true),
        ("/file.{ext}", "/file.{kind}", true),
        ("/file.{ext}", "/file.json", true),
        ("/file.{ext}", "/file.", false),
        ("/file.{ext}", "/other.{ext}", false),
        ("/file.json", "/file.{ext}", false),
        ("/{{a}}", "/{{b}}", false),
    ] {
        assert_eq!(covers(build, logged), served, "{build} for {logged}");
    }
}

#[test]
fn requests_go_to_the_route_the_router_would_pick() {
    let log = read(&[record(1, "GET", "/posts/new", 200)]);
    let usage = join(
        vec![
            route("GET", "/{*rest}"),
            route("GET", "/posts/{id}"),
            route("GET", "/posts/new"),
        ],
        &log,
        &JoinOptions::default(),
    );
    assert_eq!(requests(&usage), [("GET", "/posts/new", 1)]);
    assert_eq!(paths(&usage.idle), ["/posts/{id}", "/{*rest}"]);
}

/// The router picks the path first and the method second, so a request for a
/// path that lost its method gets a 405, not the next pattern.
#[test]
fn a_more_general_path_does_not_take_over_a_dropped_method() {
    let log = read(&[
        record(1, "GET", "/posts/new", 200),
        record(1, "HEAD", "/tags/new", 200),
        record(1, "GET", "/en/about", 200),
        record(1, "GET", "/file.tar.{ext}", 200),
    ]);
    let usage = join(
        vec![
            route("GET", "/file.{ext}"),
            route("POST", "/file.tar.{ext}"),
            route("POST", "/posts/new"),
            route("GET", "/posts/{id}"),
            route("GET", "/tags/new"),
            route("HEAD", "/tags/{id}"),
            route("POST", "/about"),
            route("GET", "/{user}/about"),
        ],
        &log,
        &JoinOptions {
            locales: &["en".to_owned()],
            ..JoinOptions::default()
        },
    );
    assert_eq!(
        gone(&usage),
        [
            ("GET", "/en/about", 1),
            ("GET", "/file.tar.{ext}", 1),
            ("GET", "/posts/new", 1)
        ]
    );
    assert_eq!(requests(&usage), [("GET", "/tags/new", 1)]);
}

#[test]
fn head_and_websocket_requests_count_for_the_route_that_answers_them() {
    let log = read(&[
        record(1, "HEAD", "/a", 200),
        record(1, "GET", "/chat", 101),
        record(1, "CONNECT", "/chat", 200),
        record(1, "HEAD", "/own", 200),
    ]);
    let usage = join(
        vec![
            route("GET", "/a"),
            route("WS", "/chat"),
            route("GET", "/own"),
            route("HEAD", "/own"),
        ],
        &log,
        &JoinOptions::default(),
    );
    assert_eq!(gone(&usage), []);
    assert_eq!(
        requests(&usage),
        [("WS", "/chat", 2), ("GET", "/a", 1), ("HEAD", "/own", 1)]
    );
}

#[test]
fn a_changed_method_is_gone_and_a_refused_one_is_not() {
    let log = read(&[
        record(1, "PUT", "/posts/{id}", 200),
        record(1, "DELETE", "/posts/{id}", 405),
        record(1, "OPTIONS", "/posts/{id}", 200),
    ]);
    let usage = join(
        vec![route("PATCH", "/posts/{id}")],
        &log,
        &JoinOptions::default(),
    );
    assert_eq!(gone(&usage), [("PUT", "/posts/{id}", 1)]);
    assert_eq!(log.refused, 1);
}

#[test]
fn a_removed_options_route_is_gone_when_the_old_listing_has_it() {
    let log = read(&[
        record(1, "OPTIONS", "/hook", 200),
        record(1, "OPTIONS", "/posts", 200),
    ]);
    let old = [route("OPTIONS", "/hook"), route("GET", "/posts")];
    let usage = join(
        vec![route("GET", "/posts")],
        &log,
        &JoinOptions {
            old_routes: Some(&old),
            ..JoinOptions::default()
        },
    );
    assert_eq!(gone(&usage), [("OPTIONS", "/hook", 1)]);
}

#[test]
fn an_unmatched_request_names_no_route() {
    let log = read(&[record(1, "GET", "_unmatched", 404)]);
    assert_eq!((log.requests, log.unmatched), (1, 1));
    let usage = join(vec![route("GET", "/")], &log, &JoinOptions::default());
    assert_eq!(gone(&usage), []);
}

#[test]
fn a_route_kept_out_of_the_log_is_not_called_idle() {
    let log = read(&[record(1, "GET", "/", 200)]);
    let usage = join(
        vec![
            route("GET", "/"),
            route("GET", "/internal/jobs"),
            route("GET", "/internals"),
            listed("GET", "/health", "framework"),
            listed("GET", "/admin", "plugin:autumn-admin"),
        ],
        &log,
        &JoinOptions {
            exclude: &["/internal/".to_owned()],
            ..JoinOptions::default()
        },
    );
    assert_eq!(paths(&usage.unlogged), ["/internal/jobs"]);
    assert_eq!(paths(&usage.idle), ["/admin", "/internals"]);
}

#[test]
fn an_ignored_prefix_is_counted_and_not_gone() {
    let log = read(&[
        record(1, "GET", "/raw/a", 200),
        record(1, "GET", "/raw/b", 200),
        record(1, "GET", "/rawer", 200),
    ]);
    let usage = join(
        vec![],
        &log,
        &JoinOptions {
            ignore: &["/raw".to_owned()],
            ..JoinOptions::default()
        },
    );
    assert_eq!(usage.ignored, 2);
    assert_eq!(gone(&usage), [("GET", "/rawer", 1)]);
}

#[test]
fn an_endpoint_neither_listing_has_is_not_gone() {
    let log = read(&[
        record(1, "POST", "/mcp", 200),
        record(1, "GET", "/feed.xml", 200),
    ]);
    let without = join(vec![], &log, &JoinOptions::default());
    assert_eq!(without.gone.len(), 2);
    let with = join(
        vec![],
        &log,
        &JoinOptions {
            old_routes: Some(&[route("GET", "/feed.xml")]),
            ..JoinOptions::default()
        },
    );
    assert_eq!(gone(&with), [("GET", "/feed.xml", 1)]);
    assert_eq!(with.unlisted, 1);
}

#[test]
fn a_page_under_a_locale_prefix_is_the_listed_page() {
    let log = read(&[
        record(1, "GET", "/en", 200),
        record(1, "GET", "/es/posts/{id}", 200),
        record(1, "GET", "/en/about", 200),
        record(1, "GET", "/fr/posts/{id}", 200),
        record(1, "GET", "/en/dropped", 200),
    ]);
    let usage = join(
        vec![
            route("GET", "/"),
            route("GET", "/about"),
            route("GET", "/posts/{id}"),
            route("GET", "/{user}/about"),
        ],
        &log,
        &JoinOptions {
            locales: &["en".to_owned(), "es".to_owned()],
            ..JoinOptions::default()
        },
    );
    assert_eq!(
        requests(&usage),
        [
            ("GET", "/", 1),
            ("GET", "/about", 1),
            ("GET", "/posts/{id}", 1)
        ]
    );
    assert_eq!(paths(&usage.idle), ["/{user}/about"]);
    assert_eq!(
        gone(&usage),
        [("GET", "/en/dropped", 1), ("GET", "/fr/posts/{id}", 1)]
    );
}

#[test]
fn a_page_kept_out_of_the_locales_is_gone_under_them() {
    let log = read(&[
        record(1, "GET", "/en/posts", 200),
        record(1, "GET", "/en/posts/{id}", 200),
        record(1, "GET", "/en/health", 200),
        record(1, "GET", "/en/postscript", 200),
    ]);
    for exclude in ["/posts", "/posts/", "/posts/*"] {
        let usage = join(
            vec![
                route("GET", "/posts"),
                route("GET", "/posts/{id}"),
                route("GET", "/postscript"),
                listed("GET", "/health", "framework"),
            ],
            &log,
            &JoinOptions {
                locales: &["en".to_owned()],
                locale_exclude: &[exclude.to_owned()],
                ..JoinOptions::default()
            },
        );
        assert_eq!(requests(&usage), [("GET", "/postscript", 1)], "{exclude}");
        assert_eq!(usage.gone.len(), 3, "{exclude}");
    }
}

#[test]
fn a_dropped_locale_is_gone_and_not_unlisted() {
    let log = read(&[
        record(1, "GET", "/es/posts", 200),
        record(1, "GET", "/pt-BR/posts", 200),
        record(1, "GET", "/raw/posts", 200),
        record(1, "GET", "/mcp", 200),
    ]);
    let listing = || vec![route("GET", "/"), route("GET", "/posts")];
    let usage = join(
        listing(),
        &log,
        &JoinOptions {
            old_routes: Some(&listing()),
            locales: &["en".to_owned()],
            ..JoinOptions::default()
        },
    );
    assert_eq!(
        gone(&usage),
        [("GET", "/es/posts", 1), ("GET", "/pt-BR/posts", 1)]
    );
    assert_eq!(usage.unlisted, 2);
}

#[test]
fn each_api_version_of_one_path_gets_its_requests() {
    let log = read(&[record(1, "GET", "/users", 200)]);
    let mut old = route("GET", "/users");
    old.api_version = Some("v1".to_owned());
    old.status = Some("deprecated".to_owned());
    let usage = join(
        vec![old, route("GET", "/users")],
        &log,
        &JoinOptions::default(),
    );
    assert_eq!(usage.used.len(), 2);
    assert!(render(&usage, &log, "x").contains("handler (deprecated)"));
}

#[test]
fn only_access_records_of_a_full_log_are_requests_in_every_format() {
    let log = r#"
# a comment
{"timestamp":"2026-12-25T10:00:00Z","target":"autumn::access","fields":{"method":"GET","route":"/a","status":200,"duration_ms":1}}
{"timestamp":"2026-12-25T10:00:00Z","target":"autumn_web::db","fields":{"method":"GET","route":"/slow","status":200,"duration_ms":900}}
{"timestamp":"2026-12-25T10:00:00Z","target":"autumn::access","fields":{"route":"/no-method","status":200,"duration_ms":1}}
2026-12-25T11:00:00Z  INFO autumn::access: request served method=get route="/a" status=200 duration_ms=3.2
  2026-12-25T12:00:00Z  INFO autumn::access: request served, method: GET, route: "/a", status: 200, duration_ms: 1.5
    at src/main.rs:6
not a record
"#;
    let log = read_access_log(log.as_bytes()).unwrap();
    assert_eq!(log.requests, 3);
    assert_eq!(log.routes.len(), 1);
    assert_eq!(log.routes[&("GET".to_owned(), "/a".to_owned())].requests, 3);
    assert_eq!(
        log.span,
        Some((
            "2026-12-25T10:00:00Z".parse().unwrap(),
            "2026-12-25T12:00:00Z".parse().unwrap()
        ))
    );
}

#[test]
fn the_report_shows_each_group_and_what_it_leaves_out() {
    let log = read(&[
        record(1, "GET", "/", 200),
        record(2, "GET", "/old", 200),
        record(3, "GET", "/raw/x", 200),
        record(4, "GET", "_unmatched", 404),
        record(5, "PUT", "/", 405),
        record(5, "POST", "/mcp", 200),
    ]);
    let usage = join(
        vec![
            route("GET", "/"),
            route("GET", "/idle"),
            route("GET", "/internal"),
        ],
        &log,
        &JoinOptions {
            old_routes: Some(&[route("GET", "/old")]),
            exclude: &["/internal".to_owned()],
            ignore: &["/raw".to_owned()],
            ..JoinOptions::default()
        },
    );
    let expected = "\u{1F342} Route usage: app.log (6 request(s), 2026-12-25T10:01:00Z to 2026-12-25T10:05:00Z)

   Routes with requests (1):
    requests  method  path  handler  last
           1  GET     /     handler  2026-12-25T10:01:00Z

   No request in this log (1):
    method  path   handler
    GET     /idle  handler

   Not in the access log (log.access_log_exclude), so not known (1):
    method  path       handler
    GET     /internal  handler

   \u{274C} Requested, but not in this build (1):
    requests  method  path  last
           1  GET     /old  2026-12-25T10:02:00Z
   Their callers get a 404 or a 405 from this build. Pass --ignore <PREFIX> for a
   route removed on purpose. An endpoint `autumn routes` does not list (MCP, a raw
   .merge()/.nest() router) shows here too, unless --old-routes is given.

   1 request(s) matched no route: 404s, and pages served from a static build.
   1 request(s) used a method their route does not take (405).
   1 request(s) to missing routes under --ignore.
   1 request(s) to endpoints the --old-routes listing does not have either: not checked.
";
    assert_eq!(render(&usage, &log, "app.log"), expected);
}

/// `run` with a log and a listing on disk.
fn run_files(log: &str, listing: &str) -> Result<i32, UsageError> {
    let dir = tempfile::tempdir().unwrap();
    let (log_path, listing_path) = (dir.path().join("app.log"), dir.path().join("routes.json"));
    std::fs::write(&log_path, log).unwrap();
    std::fs::write(&listing_path, listing).unwrap();
    run(&UsageOptions {
        package: None,
        bin: None,
        features: CargoFeatures::default(),
        profile: CargoProfile::default(),
        log: &log_path,
        routes: Some(&listing_path),
        old_routes: None,
        ignore: &[],
    })
}

#[test]
fn the_exit_code_says_whether_a_requested_route_is_missing() {
    let listing = serde_json::to_string(&[route("GET", "/a")]).unwrap();
    assert_eq!(
        run_files(&record(1, "GET", "/a", 200), &listing).unwrap(),
        0
    );
    assert_eq!(
        run_files(&record(1, "GET", "/b", 200), &listing).unwrap(),
        EXIT_GONE
    );
}

#[test]
fn a_log_or_a_listing_that_says_nothing_is_an_error() {
    let message = |error: UsageError| {
        let exit = Exit::from(error);
        assert_eq!(exit.code(), 1);
        exit.message().unwrap().to_owned()
    };
    let text = message(run_files("hello\n", "[]").unwrap_err());
    assert!(text.contains("holds no access-log record"), "{text}");
    let text = message(run_files(&record(1, "GET", "/", 200), "not json").unwrap_err());
    assert!(text.contains("is not a route listing"), "{text}");

    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("app.log");
    let missing = dir.path().join("missing");
    let mut opts = UsageOptions {
        package: None,
        bin: None,
        features: CargoFeatures::default(),
        profile: CargoProfile::default(),
        log: &missing,
        routes: Some(&missing),
        old_routes: None,
        ignore: &[],
    };
    let text = message(run(&opts).unwrap_err());
    assert!(text.contains("Failed to read the log"), "{text}");
    std::fs::write(&log, record(1, "GET", "/", 200)).unwrap();
    opts.log = &log;
    let text = message(run(&opts).unwrap_err());
    assert!(text.contains("Failed to read "), "{text}");
}
