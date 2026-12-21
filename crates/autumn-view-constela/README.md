# autumn-view-constela

**Experimental.** Lowers an evaluated
[Constela](../../docs/guide/constela.md) document to an
[autumn-view](../autumn-view/README.md) tree, so UI a language model wrote
reaches every autumn-view renderer: HTML through autumn-ui, the headless test
screen, and the JSON a native client draws.

It is phase 2, steps 2 to 5, of
[ADR 0060](../../docs/adr/0060-autumn-view-semantic-ui.md) (amendment 1). It
is not published. Once the ADR is accepted it folds into autumn-view as a
`constela` feature.

```text
 JSON ─parse─▶ Document ─evaluate─▶ EvaluatedUi ─lower─▶ View ─▶ HTML, Screen, JSON
                  │
                  └─check─▶ every lowering fault, at JSON paths
```

- **Hosts.** A document asks for layout with `data-view` markers:
  `stack`, `row`, `card`, `list`, `item` and `empty` are built in, with props
  as `data-view-<prop>` attributes. An app adds its own with
  `Lowering::host`; a host draws a bound action with `Host::offer`, which
  keeps the look and label the app's offer fixes. The markers are plain data
  attributes, so the same document is valid upstream and renders through
  `Document::render`.
- **Actions.** A button lowers only through the app's `Allowlist` of
  `Offer`s. The view carries the app's own action, decoded by its
  `Action::from_ref` and written back by `to_ref`. Payloads are flat objects of
  at most 16 scalar fields. On the page's route, `Allowlist::decode` accepts
  exactly the actions a lowered page can carry.
- **Raw.** Every other element lowers whole to `View::Raw`, holding
  Constela's own escaped markup. A binding, a host marker, a form that would
  submit a request, or an id or URL fragment in the `view-` namespace inside
  it refuses the document. `require_portable` refuses `Raw` altogether.
- **Bounds.** A lowered tree stays inside the wire's depth, node and byte
  limits with room for the app's page around it, so a native client decodes
  whatever the lowering accepts.
- **Errors.** A `LowerError` holds Constela diagnostics and converts into a
  `ConstelaError`, which Autumn answers with `422` and the repair JSON.

`examples/view-tasks` serves a generated task list at `/generated`. The guide
section is "Rendering through autumn-view" in
[`docs/guide/constela.md`](../../docs/guide/constela.md).
