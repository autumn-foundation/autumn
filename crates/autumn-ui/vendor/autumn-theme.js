// Applies the saved theme before the first paint (autumn-ui scripts::THEME_JS).
// A page whose server could not read the autumn.theme cookie (an edge
// capsule, a shared cache) loads this as a blocking script in <head>. It sets
// data-theme on <html> the way the server would. A page that already has
// data-theme keeps it: the app chose that theme.
(function () {
  var root = document.documentElement;
  if (root.hasAttribute("data-theme")) return;
  var pairs = document.cookie.split(";");
  for (var i = 0; i < pairs.length; i++) {
    var pair = pairs[i].trim();
    if (pair.indexOf("autumn.theme=") !== 0) continue;
    // The first valid value wins, as on the server. "system" sets nothing.
    var value = pair.slice("autumn.theme=".length).trim();
    if (value === "system") return;
    if (value === "light" || value === "dark") {
      root.setAttribute("data-theme", value);
      return;
    }
  }
})();
