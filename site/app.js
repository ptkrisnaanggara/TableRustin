// Fills in the download links from the latest GitHub release and points the
// hero button at the visitor's platform. Without JavaScript, or if GitHub
// cannot be reached, every link still goes to the latest release page.
(function () {
  var repo = "ptkrisnaanggara/TableRustin";
  var ua = navigator.userAgent || "";
  var platform = (navigator.userAgentData && navigator.userAgentData.platform) || navigator.platform || "";
  var os = /Mac/i.test(platform + ua) && !/iPhone|iPad/i.test(ua) ? "mac"
    : /Win/i.test(platform + ua) ? "windows"
    : /Linux|X11/i.test(platform + ua) && !/Android/i.test(ua) ? "linux"
    : null;
  var names = { mac: "macOS", windows: "Windows", linux: "Linux" };

  var card = os && document.querySelector('.platform[data-os="' + os + '"]');
  if (card) card.classList.add("recommended");
  var hero = document.getElementById("hero-download");
  if (os) hero.querySelector("span").textContent = "Download for " + names[os];

  fetch("https://api.github.com/repos/" + repo + "/releases/latest", {
    headers: { Accept: "application/vnd.github+json" }
  })
    .then(function (r) { return r.ok ? r.json() : Promise.reject(r.status); })
    .then(function (rel) {
      var assets = rel.assets || [];
      var find = function (suffix) {
        for (var i = 0; i < assets.length; i++) {
          if (assets[i].name.slice(-suffix.length) === suffix) return assets[i];
        }
        return null;
      };
      document.querySelectorAll("[data-asset]").forEach(function (a) {
        var asset = find(a.getAttribute("data-asset"));
        if (asset) {
          a.href = asset.browser_download_url;
          a.title = asset.name + " · " + (asset.size / 1048576).toFixed(1) + " MB";
        }
      });
      document.querySelectorAll("[data-size-of]").forEach(function (p) {
        var asset = find(p.getAttribute("data-size-of"));
        if (asset) p.textContent += " · " + (asset.size / 1048576).toFixed(0) + " MB";
      });
      var version = (rel.tag_name || "").replace(/^v/, "");
      var date = rel.published_at ? new Date(rel.published_at).toLocaleDateString(undefined, { year: "numeric", month: "short", day: "numeric" }) : "";
      document.getElementById("dl-version").textContent =
        "Version " + version + (date ? " · " + date : "");
      document.getElementById("hero-meta").textContent =
        "Version " + version + " · Free and open source · macOS, Windows and Linux";
      if (card) {
        var primary = card.querySelector("a.btn.primary");
        if (primary && primary.href.indexOf("/download/") > 0) hero.href = primary.href;
      }
    })
    .catch(function () { /* keep the release-page links */ });
})();
