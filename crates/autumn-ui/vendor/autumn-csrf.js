// Fills CSRF tokens from the origin (autumn-ui scripts::CSRF_JS).
// An edge page cannot read the HttpOnly CSRF cookie, so it renders each token
// slot empty and marks it data-autumn-csrf: a hidden <input> in a form, and
// <meta name="csrf-token">. This script asks the origin for the token once,
// at GET /_autumn/csrf, and fills each slot. A form or an htmx request that
// starts before the answer waits for it. Load it with defer.
(function () {
  var PATH = "/_autumn/csrf";
  var MARK = "[data-autumn-csrf]";
  var info = null;
  var done = false;
  var pending = null;

  function valid(body) {
    return body && typeof body.token === "string" && typeof body.field === "string"
      && typeof body.header === "string";
  }

  function fill() {
    if (!info) return;
    document.querySelectorAll("input" + MARK).forEach(function (input) {
      input.name = info.field;
      input.value = info.token;
    });
    document.querySelectorAll("meta" + MARK).forEach(function (meta) {
      meta.setAttribute("content", info.token);
      meta.setAttribute("data-header", info.header);
    });
  }

  function load() {
    if (!pending) {
      pending = fetch(PATH, {
        credentials: "same-origin",
        cache: "no-store",
        headers: { Accept: "application/json" }
      })
        .then(function (res) { return res.ok ? res.json() : null; })
        .then(function (body) { if (valid(body)) info = body; })
        .catch(function () {})
        .then(function () { done = true; fill(); });
    }
    return pending;
  }

  function waiting() {
    return !info && !done && document.querySelector(MARK) !== null;
  }

  // A plain form submit. An htmx form has already called preventDefault.
  document.addEventListener("submit", function (evt) {
    var form = evt.target;
    if (evt.defaultPrevented || !waiting() || !form.querySelector("input" + MARK)) return;
    evt.preventDefault();
    var submitter = evt.submitter;
    load().then(function () {
      if (submitter) form.requestSubmit(submitter);
      else form.requestSubmit();
    });
  });

  // An htmx request that writes. It keeps its hx-confirm question.
  document.addEventListener("htmx:confirm", function (evt) {
    var detail = evt.detail;
    if (!detail || !detail.verb || detail.verb.toLowerCase() === "get" || !waiting()) return;
    evt.preventDefault();
    load().then(function () { detail.issueRequest(); });
  });

  document.addEventListener("htmx:configRequest", function (evt) {
    if (!info || !evt.detail || !evt.detail.headers) return;
    if (document.querySelector(MARK) !== null) evt.detail.headers[info.header] = info.token;
  });

  // Swapped-in content can bring new slots.
  document.addEventListener("htmx:load", function () {
    if (info) fill();
    else if (document.querySelector(MARK) !== null) load();
  });

  if (document.querySelector(MARK) !== null) load();
})();
