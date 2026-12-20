//! Isolated test: a Constela document in, bounded memory out (#2626).
//!
//! Each case builds a hostile document from a known amplification shape, then
//! measures the peak live bytes of parse (with validation), render and each
//! dispatch. Each peak must stay under [`bound`]. The largest-size test
//! separates the fixed code from the old code by a wide margin. The proptest
//! varies the sizes; at small sizes a leak can stay under the bound, so it
//! finds large leaks only.
//!
//! Own binary: `allocation-counter` installs a global allocator. See
//! CLAUDE.md, "Isolated Integration Tests". Counting is per thread.

use autumn_web::constela::{Document, Limits, RenderContext};
use proptest::prelude::*;
use serde_json::{Map, Value, json};

/// Fixed headroom: one render may use its 4 MiB allocation budget, its
/// evaluated tree, its 4 MiB output, the growth slack of the output buffer,
/// and escape copies.
///
/// The evaluated tree is at most `max_nodes × STRUCT_PER_NODE + 4 ×
/// max_output_bytes`, 31 577 216 bytes at the default limits (see
/// `TreeBytes` in `src/constela/budget.rs`), and it is written into the
/// output while it is alive. A real document stays well under that bound:
/// the structure term is largest for portals with long targets, which the
/// allocation budget stops long before the node limit, and a binding keeps
/// under three bytes for each byte it writes. The largest tree measured,
/// `tree_mix` below, is about 22 MB, and its render peaks at about 25 MiB
/// with 4 MiB of markup; with a long title in the allocation budget as well
/// the peak is about 25.3 MiB.
const FIXED: u64 = 40 * 1024 * 1024;

/// Bytes the pipeline may use for each byte of input. Parse keeps a JSON tree
/// and a typed tree of the source.
const PER_INPUT_BYTE: u64 = 24;

/// The peak live bytes a case may reach.
const fn bound(source: &str, state_bytes: usize) -> u64 {
    FIXED + PER_INPUT_BYTE * (source.len() as u64 + state_bytes as u64)
}

/// One hostile document, and the app state the host would give it.
#[derive(Debug)]
struct Case {
    source: String,
    state: Map<String, Value>,
    state_bytes: usize,
}

fn blob_state(bytes: usize) -> (Map<String, Value>, usize) {
    let mut state = Map::new();
    state.insert("blob".into(), Value::String("x".repeat(bytes)));
    (state, bytes)
}

/// `set t_i = state(blob)`, `n` times.
fn read_fan_out(n: usize, blob: usize) -> Case {
    let fields: Vec<String> = (0..n)
        .map(|i| format!(r#""t{i}":{{"type":"string","initial":""}}"#))
        .collect();
    let steps: Vec<String> = (0..n)
        .map(|i| {
            format!(r#"{{"do":"set","target":"t{i}","value":{{"expr":"state","name":"blob"}}}}"#)
        })
        .collect();
    let source = format!(
        r#"{{"version":"1.0",
            "state":{{"blob":{{"type":"string","initial":""}},{}}},
            "actions":[{{"name":"go","steps":[{}]}}],
            "view":{{"kind":"element","tag":"div"}}}}"#,
        fields.join(","),
        steps.join(",")
    );
    let (state, state_bytes) = blob_state(blob);
    Case {
        source,
        state,
        state_bytes,
    }
}

/// An `each` of `n` empty portals, each with a long target. A
/// target over 256 bytes fails validation; a shorter one reaches the render.
fn portal_targets(n: usize, target: usize) -> Case {
    let source = format!(
        r#"{{"version":"1.0",
            "state":{{"rows":{{"type":"list","initial":[]}}}},
            "view":{{"kind":"each","items":{{"expr":"state","name":"rows"}},"as":"r",
              "body":{{"kind":"portal","target":"{}","children":[]}}}}}}"#,
        "t".repeat(target)
    );
    let mut state = Map::new();
    state.insert("rows".into(), Value::Array(vec![json!(1); n]));
    Case {
        source,
        state,
        state_bytes: n * 8,
    }
}

/// One call that omits `n` required props of a long-named
/// component.
fn missing_props(n: usize, name: usize) -> Case {
    let name = "C".repeat(name);
    let params: Vec<String> = (0..n)
        .map(|i| format!(r#""p{i}":{{"type":"string"}}"#))
        .collect();
    let source = format!(
        r#"{{"version":"1.0",
            "components":{{"{name}":{{"params":{{{}}},"view":{{"kind":"element","tag":"div"}}}}}},
            "view":{{"kind":"component","name":"{name}"}}}}"#,
        params.join(",")
    );
    Case {
        source,
        state: Map::new(),
        state_bytes: 0,
    }
}

/// An `each` of `rows` × `cols` copies of `body`, nested two deep so a
/// document reaches the node limit under the 5 000-iteration limit.
fn repeated(body: &str, rows: usize, cols: usize) -> Case {
    let source = format!(
        r#"{{"version":"1.0",
            "state":{{"rows":{{"type":"list","initial":[]}},"cols":{{"type":"list","initial":[]}}}},
            "actions":[{{"name":"a","steps":[]}}],
            "view":{{"kind":"element","tag":"div","children":[
              {{"kind":"each","items":{{"expr":"state","name":"rows"}},"as":"r",
                "body":{{"kind":"each","items":{{"expr":"state","name":"cols"}},"as":"c","body":{body}}}}}]}}}}"#
    );
    let mut state = Map::new();
    state.insert("rows".into(), Value::Array(vec![json!(1); rows]));
    state.insert("cols".into(), Value::Array(vec![json!(1); cols]));
    Case {
        source,
        state,
        state_bytes: (rows + cols) * 8,
    }
}

/// An element with `attrs` bare `data-*` attributes, `rows` × 5 000 times:
/// the evaluated tree keeps each name and two bytes of length for each
/// attribute, about as many bytes as the markup. 5 000 × 92 is just under
/// the 4 MiB markup cap.
fn attribute_flood(rows: usize, attrs: usize) -> Case {
    let props: Vec<String> = (0..attrs)
        .map(|i| format!(r#""data-a{i}":{{"expr":"lit","value":true}}"#))
        .collect();
    repeated(
        &format!(
            r#"{{"kind":"element","tag":"i","props":{{{}}}}}"#,
            props.join(",")
        ),
        rows,
        5_000,
    )
}

/// One kind of small node, about 45 000 times: the tree's fixed structure
/// at the node limit.
fn node_flood(kind: usize) -> Case {
    let body = match kind % 4 {
        0 => r#"{"kind":"element","tag":"br"}"#,
        1 => {
            r#"{"kind":"code","language":{"expr":"lit","value":"rust"},"content":{"expr":"lit","value":"x"}}"#
        }
        2 => {
            r#"{"kind":"element","tag":"i","props":{
              "dir":{"expr":"lit","value":true},"rel":{"expr":"lit","value":true},
              "min":{"expr":"lit","value":true},"max":{"expr":"lit","value":true},
              "low":{"expr":"lit","value":true},"alt":{"expr":"lit","value":true},
              "lang":{"expr":"lit","value":true},"open":{"expr":"lit","value":true},
              "onA":{"event":"a","action":"a"},"onB":{"event":"b","action":"a"}}}"#
        }
        _ => {
            r#"{"kind":"island","id":"x","strategy":"load","content":{"kind":"element","tag":"br"}}"#
        }
    };
    let rows = if kind % 4 == 3 { 4 } else { 9 };
    repeated(body, rows, 5_000)
}

/// The most evaluated tree a document fits under the default limits: near
/// 50 000 nodes and 4 MiB of markup, spent where the tree keeps the most.
///
/// 13 600 empty portals with 256-byte targets (296 bytes of tree each, no
/// markup), 34 400 empty `code` nodes (240 bytes of tree for 24 of markup),
/// and 1 410 `br` elements with 100 bindings of one- and two-byte events
/// each (about 66 bytes of tree for each 23 of markup). The tree comes to
/// about 22 MB against its 31 577 216-byte bound, with 4.2 MB of markup.
fn tree_mix() -> Case {
    let events: Vec<String> = (b'a'..=b'z')
        .map(|c| char::from(c).to_string())
        .chain((b'a'..=b'z').flat_map(|a| {
            (b'a'..=b'z').map(move |b| format!("{}{}", char::from(a), char::from(b)))
        }))
        .take(100)
        .collect();
    let bindings: Vec<String> = events
        .iter()
        .map(|event| format!(r#""on{event}":{{"event":"{event}","action":"a"}}"#))
        .collect();
    let each = |outer: &str, inner: &str, body: &str| {
        format!(
            r#"{{"kind":"each","items":{{"expr":"state","name":"{outer}"}},"as":"o",
                "body":{{"kind":"each","items":{{"expr":"state","name":"{inner}"}},"as":"i","body":{body}}}}}"#
        )
    };
    let portal = format!(
        r#"{{"kind":"portal","target":"{}","children":[]}}"#,
        "t".repeat(256)
    );
    let code = r#"{"kind":"code","language":{"expr":"lit","value":""},"content":{"expr":"lit","value":""}}"#;
    let br = format!(
        r#"{{"kind":"element","tag":"br","props":{{{}}}}}"#,
        bindings.join(",")
    );
    let lists = [
        ("p1", 100),
        ("p2", 136),
        ("c1", 200),
        ("c2", 172),
        ("b1", 10),
        ("b2", 141),
    ];
    let declared: Vec<String> = lists
        .iter()
        .map(|(name, _)| format!(r#""{name}":{{"type":"list","initial":[]}}"#))
        .collect();
    let source = format!(
        r#"{{"version":"1.0",
            "state":{{{}}},
            "actions":[{{"name":"a","steps":[]}}],
            "view":{{"kind":"element","tag":"div","children":[{},{},{}]}}}}"#,
        declared.join(","),
        each("p1", "p2", &portal),
        each("c1", "c2", code),
        each("b1", "b2", &br),
    );
    let mut state = Map::new();
    for (name, len) in lists {
        state.insert(name.into(), Value::Array(vec![json!(1); len]));
    }
    Case {
        source,
        state,
        state_bytes: 759 * 8,
    }
}

/// Nested loops over one large row. Each level copied every outer binding.
fn nested_loops(depth: usize, blob: usize) -> Case {
    let mut view = r#"{"kind":"text","value":{"expr":"lit","value":"."}}"#.to_string();
    for level in 0..depth {
        view = format!(
            r#"{{"kind":"each","items":{{"expr":"state","name":"rows"}},"as":"v{level}","body":{view}}}"#
        );
    }
    let source = format!(
        r#"{{"version":"1.0","state":{{"rows":{{"type":"list","initial":[]}}}},"view":{view}}}"#
    );
    let mut state = Map::new();
    state.insert(
        "rows".into(),
        Value::Array(vec![Value::String("x".repeat(blob))]),
    );
    Case {
        source,
        state,
        state_bytes: blob,
    }
}

/// A component that passes a large param to itself through a chain of
/// components, with a loop in each.
fn param_chain(depth: usize, blob: usize) -> Case {
    let mut components = Vec::new();
    for level in 0..depth {
        let inner = if level + 1 == depth {
            r#"{"kind":"text","value":{"expr":"lit","value":"."}}"#.to_string()
        } else {
            format!(
                r#"{{"kind":"component","name":"C{}","props":{{"p":{{"expr":"param","name":"p"}}}}}}"#,
                level + 1
            )
        };
        components.push(format!(
            r#""C{level}":{{"params":{{"p":{{"type":"json"}}}},"view":{{"kind":"each",
               "items":{{"expr":"lit","value":[1,2,3]}},"as":"r","body":{inner}}}}}"#
        ));
    }
    let source = format!(
        r#"{{"version":"1.0","state":{{"blob":{{"type":"string","initial":""}}}},
            "components":{{{}}},
            "view":{{"kind":"component","name":"C0","props":{{"p":{{"expr":"state","name":"blob"}}}}}}}}"#,
        components.join(",")
    );
    let (state, state_bytes) = blob_state(blob);
    Case {
        source,
        state,
        state_bytes,
    }
}

/// Measure parse, render and each dispatch as separate steps, and check each
/// one against the bound. Each step gets its own budget, so each is measured
/// alone. Errors are expected: a hostile document should fail, and fail
/// cheaply. The host state is built outside the measured steps.
fn check(case: &Case) -> Result<(), TestCaseError> {
    let limit = bound(&case.source, case.state_bytes);
    let mut steps = Vec::new();

    let mut parsed = None;
    let info = allocation_counter::measure(|| {
        parsed = Document::parse(&case.source, &Limits::unbounded()).ok();
    });
    steps.push(("parse".to_string(), info.bytes_max));

    if let Some(document) = parsed {
        let mut ctx = RenderContext {
            state: document.initial_state(),
            ..RenderContext::default()
        };
        ctx.state
            .extend(case.state.iter().map(|(k, v)| (k.clone(), v.clone())));
        let info = allocation_counter::measure(|| {
            drop(std::hint::black_box(document.render(&ctx)));
        });
        steps.push(("render".to_string(), info.bytes_max));

        for name in document.action_names() {
            let mut state = ctx.state.clone();
            let info = allocation_counter::measure(|| {
                drop(std::hint::black_box(document.dispatch(
                    name,
                    &mut state,
                    &Map::new(),
                )));
            });
            steps.push((format!("dispatch {name}"), info.bytes_max));
        }
    }

    for (step, peak) in steps {
        prop_assert!(
            peak <= limit,
            "{step}: peak {peak} bytes, bound {limit} bytes, source {} bytes",
            case.source.len()
        );
    }
    Ok(())
}

fn cases() -> impl Strategy<Value = Case> {
    prop_oneof![
        (500usize..=2_000, 16usize..=64).prop_map(|(n, kib)| read_fan_out(n, kib * 1024)),
        (1_000usize..=5_000, 1usize..=64).prop_map(|(n, kib)| portal_targets(n, kib * 1024)),
        (1_000usize..=5_000, 1usize..=256).prop_map(|(n, bytes)| portal_targets(n, bytes)),
        (500usize..=2_000, 8usize..=50).prop_map(|(n, kib)| missing_props(n, kib * 1024)),
        (8usize..=20, 256usize..=1_024).prop_map(|(d, kib)| nested_loops(d, kib * 1024)),
        (8usize..=40, 256usize..=1_024).prop_map(|(d, kib)| param_chain(d, kib * 1024)),
        (1usize..=2, 1usize..=120).prop_map(|(rows, attrs)| attribute_flood(rows, attrs)),
        (0usize..4).prop_map(node_flood),
    ]
}

proptest! {
    // Each case moves megabytes. A few cases per shape is enough to vary the
    // sizes; the shapes are what the test is about.
    #![proptest_config(ProptestConfig { cases: 24, ..ProptestConfig::default() })]

    #[test]
    fn a_hostile_document_uses_bounded_memory(case in cases()) {
        check(&case)?;
    }
}

/// Each shape at its largest size, so every shape runs on every test run.
#[test]
fn each_shape_at_its_largest_size_is_bounded() {
    let cases = [
        ("read fan-out", read_fan_out(2_000, 64 * 1024)),
        ("long portal targets", portal_targets(5_000, 64 * 1024)),
        ("rendered portal targets", portal_targets(5_000, 256)),
        ("missing props", missing_props(2_000, 50 * 1024)),
        ("nested loops", nested_loops(20, 1024 * 1024)),
        ("param chain", param_chain(40, 1024 * 1024)),
        (
            "attribute flood under the markup cap",
            attribute_flood(1, 92),
        ),
        (
            "attribute flood over the markup cap",
            attribute_flood(1, 120),
        ),
        ("element flood", node_flood(0)),
        ("code flood", node_flood(1)),
        ("short attribute and binding flood", node_flood(2)),
        ("island flood", node_flood(3)),
        ("portals, empty code and short bindings", tree_mix()),
    ];
    // Check every shape before failing, so one run names each leak.
    let failures: Vec<String> = cases
        .iter()
        .filter_map(|(name, case)| check(case).err().map(|err| format!("{name}: {err}")))
        .collect();
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// The mixed shape renders, so its tree is built whole rather than cut off
/// by a limit.
#[test]
fn the_tree_mix_renders_at_the_default_limits() {
    let case = tree_mix();
    let document = Document::parse(&case.source, &Limits::default()).expect("valid");
    let mut ctx = RenderContext {
        state: document.initial_state(),
        ..RenderContext::default()
    };
    ctx.state.extend(case.state);
    let ui = document.render(&ctx).expect("inside every default limit");
    assert_eq!(ui.portals.len(), 13_600);
    assert!(ui.body.0.len() > 4_000_000, "{}", ui.body.0.len());
}

/// A small, ordinary document uses less than 1 MiB. This checks that the
/// measurement sees the pipeline at all.
#[test]
fn an_ordinary_document_is_far_under_the_bound() {
    let case = Case {
        source: r#"{"version":"1.0",
            "state":{"rows":{"type":"list","initial":["a","b","c"]}},
            "view":{"kind":"each","items":{"expr":"state","name":"rows"},"as":"r",
              "body":{"kind":"element","tag":"p","children":[
                {"kind":"text","value":{"expr":"var","name":"r"}}]}}}"#
            .to_string(),
        state: Map::new(),
        state_bytes: 0,
    };
    let info = allocation_counter::measure(|| {
        let document = Document::parse(&case.source, &Limits::default()).expect("valid");
        let ctx = RenderContext {
            state: document.initial_state(),
            ..RenderContext::default()
        };
        let ui = document.render(&ctx).expect("renders");
        assert_eq!(ui.body.0, "<p>a</p><p>b</p><p>c</p>");
    });
    assert!(info.bytes_max > 0, "the allocator counted nothing");
    assert!(
        info.bytes_max < 1024 * 1024,
        "peak {} bytes",
        info.bytes_max
    );
}
