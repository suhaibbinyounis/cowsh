(function () {
  var root = document.documentElement;
  var rootPrefix = root.dataset.root || "./";
  var currentBuild = root.dataset.build || "";
  var searchIndexUrl = root.dataset.searchIndex || rootPrefix + "search-index.json";

  // 0. Network-first Service Worker + background freshness validation so users
  // never remain stuck on GitHub Pages' 10-minute max-age HTTP cache.
  if ("serviceWorker" in navigator) {
    navigator.serviceWorker
      .register(rootPrefix + "sw.js", { updateViaCache: "none" })
      .then(function (reg) {
        try {
          reg.update();
        } catch (_) {}
      })
      .catch(function () {});
  }

  var lastVersionCheckAt = 0;
  var refreshInFlight = false;
  function checkForFreshBuild() {
    if (!currentBuild || refreshInFlight) return;
    var now = Date.now();
    if (now - lastVersionCheckAt < 3000) return;
    lastVersionCheckAt = now;
    fetch(rootPrefix + "version.json", { cache: "no-cache", credentials: "same-origin" })
      .then(function (r) {
        return r.ok ? r.json() : null;
      })
      .then(function (data) {
        if (!data || !data.build || data.build === currentBuild) return;
        try {
          if (sessionStorage.getItem("cowsh-wiki-reloaded") === data.build) return;
          sessionStorage.setItem("cowsh-wiki-reloaded", data.build);
        } catch (_) {}
        refreshInFlight = true;
        fetch(window.location.href.split("#")[0], {
          cache: "reload",
          credentials: "same-origin",
        })
          .catch(function () {})
          .finally(function () {
            window.location.reload();
          });
      })
      .catch(function () {});
  }

  checkForFreshBuild();
  window.addEventListener("pageshow", function (ev) {
    if (ev.persisted) checkForFreshBuild();
  });
  document.addEventListener("visibilitychange", function () {
    if (document.visibilityState === "visible") checkForFreshBuild();
  });

  // 1. Theme switcher (system -> light -> dark -> system)
  var themeBtn = document.getElementById("theme-toggle-btn");
  var themeLabel = document.getElementById("theme-label");
  var metaScheme = document.querySelector('meta[name="color-scheme"]');

  function getSavedTheme() {
    try {
      return localStorage.getItem("cowsh-wiki-theme") || "auto";
    } catch (_) {
      return "auto";
    }
  }

  function applyTheme(mode) {
    if (mode === "light" || mode === "dark") {
      root.setAttribute("data-theme", mode);
      if (metaScheme) metaScheme.setAttribute("content", mode);
      try {
        localStorage.setItem("cowsh-wiki-theme", mode);
      } catch (_) {}
    } else {
      root.removeAttribute("data-theme");
      if (metaScheme) metaScheme.setAttribute("content", "light dark");
      try {
        localStorage.removeItem("cowsh-wiki-theme");
      } catch (_) {}
      mode = "auto";
    }
    if (themeLabel) {
      themeLabel.textContent =
        mode === "dark" ? "Dark" : mode === "light" ? "Light" : "Auto";
    }
    if (themeBtn) {
      themeBtn.setAttribute("aria-label", "Theme: " + mode + ". Click to switch.");
    }
  }

  applyTheme(getSavedTheme());
  if (themeBtn) {
    themeBtn.addEventListener("click", function () {
      var cur = getSavedTheme();
      var next = cur === "auto" ? "light" : cur === "light" ? "dark" : "auto";
      applyTheme(next);
    });
  }

  // 2. Backdrop click close helper for native modal dialogs
  function wireBackdropClose(dialogEl) {
    if (!dialogEl) return;
    dialogEl.addEventListener("click", function (ev) {
      if (ev.target === dialogEl) {
        dialogEl.close();
      }
    });
  }

  // 3. Mobile Navigation Drawer (<dialog>)
  var navBtn = document.getElementById("open-nav-btn");
  var navDialog = document.getElementById("nav-dialog");
  if (navBtn && navDialog) {
    wireBackdropClose(navDialog);
    navBtn.addEventListener("click", function () {
      navDialog.showModal();
      navBtn.setAttribute("aria-expanded", "true");
    });
    navDialog.addEventListener("close", function () {
      navBtn.setAttribute("aria-expanded", "false");
    });
    navDialog.addEventListener("click", function (ev) {
      if (ev.target && ev.target.closest("a")) {
        navDialog.close();
      }
    });
  }

  // 4. Local Search Modal (<dialog>)
  var searchBtn = document.getElementById("open-search-btn");
  var searchDialog = document.getElementById("search-dialog");
  var searchInput = document.getElementById("wiki-search-input");
  var searchResults = document.getElementById("search-results");
  var searchStatus = document.getElementById("search-status");
  var searchIndexCache = null;

  function loadSearchIndex() {
    if (searchIndexCache) return Promise.resolve(searchIndexCache);
    return fetch(searchIndexUrl)
      .then(function (r) {
        return r.json();
      })
      .then(function (data) {
        searchIndexCache = Array.isArray(data) ? data : [];
        return searchIndexCache;
      })
      .catch(function () {
        return [];
      });
  }

  function scoreItem(item, terms) {
    var titleLc = (item.title || "").toLowerCase();
    var bodyLc = (
      (item.section || "") +
      " " +
      (item.snippet || "") +
      " " +
      (item.keywords || "")
    ).toLowerCase();
    var score = 0;
    for (var i = 0; i < terms.length; i++) {
      var t = terms[i];
      if (titleLc.indexOf(t) !== -1) score += 10;
      else if (bodyLc.indexOf(t) !== -1) score += 3;
      else return 0;
    }
    if (!item.url || item.url.indexOf("#") === -1) score += 2;
    return score;
  }

  function renderResults(items, query) {
    if (!searchResults || !searchStatus) return;
    searchResults.innerHTML = "";
    var terms = query.trim().toLowerCase().split(/\s+/).filter(Boolean);
    if (terms.length === 0) {
      searchStatus.textContent = "Showing top wiki articles (" + items.length + " indexed sections).";
      items
        .filter(function (it) {
          return (it.url || "").indexOf("#") === -1;
        })
        .slice(0, 10)
        .forEach(appendResultItem);
      return;
    }

    var ranked = [];
    for (var i = 0; i < items.length; i++) {
      var sc = scoreItem(items[i], terms);
      if (sc > 0) ranked.push({ item: items[i], score: sc });
    }
    ranked.sort(function (a, b) {
      return b.score - a.score;
    });
    var top = ranked.slice(0, 16);
    searchStatus.textContent =
      top.length === 0
        ? 'No matching sections for "' + query + '".'
        : "Showing " + top.length + " matching sections.";
    for (var j = 0; j < top.length; j++) {
      appendResultItem(top[j].item);
    }
  }

  function appendResultItem(it) {
    var li = document.createElement("li");
    var a = document.createElement("a");
    a.href = rootPrefix + (it.url || "");
    var strong = document.createElement("strong");
    strong.textContent = it.title || "";
    var span = document.createElement("span");
    span.textContent = (it.section || "") + (it.snippet ? " · " + it.snippet : "");
    a.appendChild(strong);
    a.appendChild(span);
    a.addEventListener("click", function () {
      if (searchDialog && searchDialog.open) searchDialog.close();
    });
    li.appendChild(a);
    searchResults.appendChild(li);
  }

  function openSearch() {
    if (!searchDialog) return;
    searchDialog.showModal();
    loadSearchIndex().then(function (items) {
      renderResults(items, searchInput ? searchInput.value : "");
    });
    if (searchInput) searchInput.focus();
  }

  if (searchBtn && searchDialog) {
    wireBackdropClose(searchDialog);
    searchBtn.addEventListener("click", openSearch);
    if (searchInput) {
      searchInput.addEventListener("input", function () {
        loadSearchIndex().then(function (items) {
          renderResults(items, searchInput.value);
        });
      });
    }
  }

  document.addEventListener("keydown", function (ev) {
    if (ev.key === "/" && !ev.ctrlKey && !ev.metaKey && !ev.altKey) {
      var tag = ev.target && ev.target.tagName;
      if (tag === "INPUT" || tag === "TEXTAREA" || tag === "SELECT") return;
      ev.preventDefault();
      openSearch();
    }
  });

  // 5. Copy Code Snippet buttons
  document.querySelectorAll("button[data-copy]").forEach(function (btn) {
    btn.addEventListener("click", function () {
      var fig = btn.closest(".code-block");
      var code = fig ? fig.querySelector("pre code") : null;
      if (!code) return;
      var text = code.textContent || "";
      if (navigator.clipboard && navigator.clipboard.writeText) {
        navigator.clipboard.writeText(text).then(function () {
          btn.textContent = "Copied";
          setTimeout(function () {
            btn.textContent = "Copy";
          }, 1600);
        });
      }
    });
  });

  // 6. Scrollspy fallback for browsers without :target-current
  var tocLinks = Array.prototype.slice.call(
    document.querySelectorAll('.toc-rail .toc-nav a[href^="#"]')
  );
  if (tocLinks.length > 0 && "IntersectionObserver" in window) {
    var headingMap = new Map();
    tocLinks.forEach(function (a) {
      var id = a.getAttribute("href").slice(1);
      var target = document.getElementById(id);
      if (target) headingMap.set(target, a);
    });
    var setCurrent = function (activeLink) {
      tocLinks.forEach(function (a) {
        if (a === activeLink) {
          a.classList.add("target-current");
          a.setAttribute("aria-current", "location");
        } else {
          a.classList.remove("target-current");
          a.removeAttribute("aria-current");
        }
      });
    };
    var io = new IntersectionObserver(
      function (entries) {
        for (var i = 0; i < entries.length; i++) {
          if (entries[i].isIntersecting) {
            var link = headingMap.get(entries[i].target);
            if (link) {
              setCurrent(link);
              break;
            }
          }
        }
      },
      { rootMargin: "-72px 0px -70% 0px", threshold: 0 }
    );
    headingMap.forEach(function (_, el) {
      io.observe(el);
    });
  }
})();
