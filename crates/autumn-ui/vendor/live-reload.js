(() => {
  const endpoint = "/__autumn/live-reload";
  let version = null;
  let polling = false;

  const OVERLAY_ID = "__autumn_build_error";

  function removeBuildErrorOverlay() {
    const existing = document.getElementById(OVERLAY_ID);
    if (existing) {
      existing.remove();
    }
  }

  function renderBuildErrorOverlay(buildError) {
    if (!document.body) {
      return;
    }
    let overlay = document.getElementById(OVERLAY_ID);
    if (!overlay) {
      overlay = document.createElement("div");
      overlay.id = OVERLAY_ID;
      overlay.style.position = "fixed";
      overlay.style.top = "0";
      overlay.style.right = "0";
      overlay.style.bottom = "0";
      overlay.style.left = "0";
      overlay.style.zIndex = "2147483647";
      overlay.style.overflow = "auto";
      overlay.style.background = "rgba(12,12,16,0.97)";
      overlay.style.color = "#f5f5f5";
      overlay.style.fontFamily =
        "ui-monospace,SFMono-Regular,Menlo,Consolas,monospace";
      overlay.style.padding = "32px";
      overlay.style.boxSizing = "border-box";
      document.body.appendChild(overlay);
    }
    while (overlay.firstChild) {
      overlay.removeChild(overlay.firstChild);
    }

    const panel = document.createElement("div");
    panel.style.maxWidth = "960px";
    panel.style.margin = "0 auto";

    const banner = document.createElement("div");
    banner.style.borderLeft = "4px solid #ff5f56";
    banner.style.background = "#2a1416";
    banner.style.color = "#ffb3ad";
    banner.style.padding = "14px 18px";
    banner.style.borderRadius = "6px";
    banner.style.marginBottom = "20px";
    banner.style.fontSize = "15px";
    banner.style.fontWeight = "600";
    banner.textContent = buildError.stale
      ? "Build failed — you're viewing a stale page. Fix the errors below and save."
      : "Build failed. Fix the errors below and save.";
    panel.appendChild(banner);

    const diagnostics = Array.isArray(buildError.diagnostics)
      ? buildError.diagnostics
      : [];
    diagnostics.forEach((diag) => {
      const item = document.createElement("div");
      item.style.background = "#1a1a20";
      item.style.border = "1px solid #33333c";
      item.style.borderRadius = "6px";
      item.style.padding = "16px 18px";
      item.style.marginBottom = "16px";

      const heading = document.createElement("div");
      heading.style.color = "#ff8a80";
      heading.style.fontSize = "14px";
      heading.style.fontWeight = "700";
      heading.style.marginBottom = "6px";
      const codePrefix = diag.code ? "[" + diag.code + "] " : "";
      heading.textContent = codePrefix + (diag.message || "");
      item.appendChild(heading);

      if (diag.file) {
        const loc = document.createElement("div");
        loc.style.color = "#9aa0a6";
        loc.style.fontSize = "12px";
        loc.style.marginBottom = "10px";
        loc.textContent = diag.file + ":" + diag.line + ":" + diag.column;
        item.appendChild(loc);
      }

      const pre = document.createElement("pre");
      pre.style.margin = "0";
      pre.style.whiteSpace = "pre-wrap";
      pre.style.wordBreak = "break-word";
      pre.style.fontSize = "13px";
      pre.style.lineHeight = "1.5";
      pre.style.color = "#e8e8e8";
      const code = document.createElement("code");
      code.textContent = diag.rendered || "";
      pre.appendChild(code);
      item.appendChild(pre);

      panel.appendChild(item);
    });

    overlay.appendChild(panel);
  }


  function refreshStylesheets(nextVersion) {
    let refreshed = 0;
    document.querySelectorAll('link[rel="stylesheet"]').forEach((link) => {
      try {
        const url = new URL(link.href, window.location.href);
        if (url.origin !== window.location.origin || !url.pathname.startsWith('/static/')) {
          return;
        }
        url.searchParams.set('__autumn_reload', String(nextVersion));
        link.href = url.toString();
        refreshed += 1;
      } catch (_error) {
      }
    });
    return refreshed > 0;
  }

  async function poll() {
    if (polling || document.visibilityState === 'hidden') {
      return;
    }
    polling = true;
    try {
      const response = await fetch(endpoint + '?t=' + Date.now(), {
        cache: 'no-store',
        headers: { Accept: 'application/json' },
      });
      if (!response.ok) {
        return;
      }

      const state = await response.json();

      // A failed rebuild is surfaced as a `build_error` payload. Show the
      // overlay and RETURN without reloading — the stale binary keeps serving
      // this page so the developer keeps their scroll position and context.
      // Track the version so the next (green) build, which bumps the version
      // and drops `build_error`, triggers a real reload below.
      if (state.build_error) {
        // Only (re)build the overlay DOM when the build-error content actually
        // changes. `renderBuildErrorOverlay` tears down and recreates the whole
        // overlay subtree, which resets scroll position and clears any
        // in-progress text selection. Since we poll every 700ms, rebuilding on
        // an unchanged version would make the errors impossible to read or copy
        // once they scroll. The recorded version lives on the overlay element
        // (`data-autumn-build-error-version`) and survives across polls.
        const existingOverlay = document.getElementById(OVERLAY_ID);
        if (
          existingOverlay &&
          existingOverlay.dataset.autumnBuildErrorVersion === String(state.version)
        ) {
          version = state.version;
          return;
        }
        renderBuildErrorOverlay(state.build_error);
        const overlay = document.getElementById(OVERLAY_ID);
        if (overlay) {
          overlay.dataset.autumnBuildErrorVersion = String(state.version);
        }
        version = state.version;
        return;
      }
      // No build error: dismiss any overlay left over from a prior failure,
      // then fall through to the normal version-change reload path so the
      // recovered build reloads the page.
      removeBuildErrorOverlay();

      if (version === null) {
        version = state.version;
        return;
      }
      if (state.version === version) {
        return;
      }

      version = state.version;
      if (state.kind === 'css' && refreshStylesheets(state.version)) {
        return;
      }

      window.location.reload();
    } catch (_error) {
    } finally {
      polling = false;
    }
  }

  window.addEventListener('pageshow', () => {
    void poll();
  });
  document.addEventListener('visibilitychange', () => {
    if (document.visibilityState === 'visible') {
      void poll();
    }
  });
  setInterval(() => {
    void poll();
  }, 700);
  void poll();
})();
