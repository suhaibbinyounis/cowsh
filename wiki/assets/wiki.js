(function () {
  var root = document.documentElement.getAttribute("data-root") || "./";
  var currentBuild = document.documentElement.getAttribute("data-build") || "";
  var searchIndexUrl =
    document.documentElement.getAttribute("data-search-index") ||
    root + "search-index.json";

  // 1. Theme toggle (Auto -> Dark -> Light)
  var THEME_KEY = "cowsh-wiki-theme";
  var themeBtn = document.getElementById("theme-toggle-btn");
  var themeLabel = document.getElementById("theme-label");

  function applyTheme(mode) {
    var meta = document.querySelector('meta[name="color-scheme"]');
    if (mode === "dark" || mode === "light") {
      document.documentElement.setAttribute("data-theme", mode);
      if (meta) meta.setAttribute("content", mode);
    } else {
      document.documentElement.removeAttribute("data-theme");
      if (meta) meta.setAttribute("content", "dark light");
    }
    if (themeLabel) {
      themeLabel.textContent =
        mode === "dark" ? "Dark" : mode === "light" ? "Light" : "Auto";
    }
  }

  var savedTheme = "";
  try {
    savedTheme = localStorage.getItem(THEME_KEY) || "";
  } catch (_) {}
  applyTheme(savedTheme);

  if (themeBtn) {
    themeBtn.addEventListener("click", function () {
      var cur = "";
      try {
        cur = localStorage.getItem(THEME_KEY) || "";
      } catch (_) {}
      var next = cur === "" ? "dark" : cur === "dark" ? "light" : "";
      try {
        if (next) localStorage.setItem(THEME_KEY, next);
        else localStorage.removeItem(THEME_KEY);
      } catch (_) {}
      applyTheme(next);
    });
  }

  // 2. Hero install tab switcher
  var INSTALL_CMDS = {
    cargo: "cargo install cowsh",
    brew: "brew install suhaibbinyounis/tap/cowsh",
    script:
      "curl -fsSL https://raw.githubusercontent.com/suhaibbinyounis/cowsh/main/scripts/install.sh | bash",
    dmg: "Unsigned .dmg (macOS Gatekeeper warning — run: xattr -cr /Applications/Cowsh.app)",
  };

  var installBox = document.querySelector("[data-install-tabs]");
  if (installBox) {
    var cmdEl = installBox.querySelector("[data-install-cmd]");
    var tabs = installBox.querySelectorAll("[data-tab]");
    var copyInstallBtn = installBox.querySelector("[data-copy-install]");
    var dmgLink = installBox.querySelector("[data-dmg-link]");

    tabs.forEach(function (tab) {
      tab.addEventListener("click", function () {
        var key = tab.getAttribute("data-tab");
        if (!INSTALL_CMDS[key]) return;
        tabs.forEach(function (t) {
          var active = t === tab;
          t.classList.toggle("active", active);
          t.setAttribute("aria-selected", active ? "true" : "false");
        });
        if (cmdEl) cmdEl.textContent = INSTALL_CMDS[key];
        var isDmg = key === "dmg";
        if (copyInstallBtn) copyInstallBtn.style.display = isDmg ? "none" : "";
        if (dmgLink) dmgLink.style.display = isDmg ? "" : "none";
      });
    });

    if (copyInstallBtn && cmdEl) {
      copyInstallBtn.addEventListener("click", function () {
        copyText(cmdEl.textContent || "", copyInstallBtn);
      });
    }
  }

  // 3. Copy buttons on code blocks
  function copyText(text, btn) {
    if (!navigator.clipboard) return;
    navigator.clipboard.writeText(text).then(function () {
      var orig = btn.textContent;
      btn.textContent = "Copied";
      setTimeout(function () {
        btn.textContent = orig;
      }, 1400);
    });
  }

  document.querySelectorAll("[data-copy]").forEach(function (btn) {
    btn.addEventListener("click", function () {
      var block = btn.closest(".code-block");
      var code = block ? block.querySelector("code") : null;
      if (!code) return;
      copyText(code.textContent || "", btn);
    });
  });

  // 4. Mobile navigation drawer
  var navDialog = document.getElementById("nav-dialog");
  var openNavBtn = document.getElementById("open-nav-btn");
  if (openNavBtn && navDialog && navDialog.showModal) {
    openNavBtn.addEventListener("click", function () {
      navDialog.showModal();
      openNavBtn.setAttribute("aria-expanded", "true");
    });
    navDialog.addEventListener("close", function () {
      openNavBtn.setAttribute("aria-expanded", "false");
    });
  }

  // 5. Keyboard-navigable search modal
  var searchDialog = document.getElementById("search-dialog");
  var openSearchBtn = document.getElementById("open-search-btn");
  var searchInput = document.getElementById("wiki-search-input");
  var searchStatus = document.getElementById("search-status");
  var searchResults = document.getElementById("search-results");
  var indexData = null;
  var selectedIdx = -1;

  function loadSearchIndex() {
    if (indexData) return Promise.resolve(indexData);
    return fetch(searchIndexUrl)
      .then(function (r) {
        return r.json();
      })
      .then(function (data) {
        indexData = data;
        return data;
      });
  }

  function openSearch() {
    if (!searchDialog || !searchDialog.showModal) return;
    searchDialog.showModal();
    if (searchInput) {
      searchInput.focus();
      searchInput.select();
    }
    loadSearchIndex().then(function () {
      if (searchInput && searchInput.value.trim()) {
        renderSearch(searchInput.value);
      }
    });
  }

  function renderSearch(rawQuery) {
    if (!searchResults || !searchStatus) return;
    var q = rawQuery.trim().toLowerCase();
    selectedIdx = -1;
    if (!q) {
      searchResults.innerHTML = "";
      searchStatus.textContent = "Type to search across all pages and sections.";
      return;
    }
    if (!indexData) {
      searchStatus.textContent = "Loading search index...";
      return;
    }
    var terms = q.split(/\s+/).filter(Boolean);
    var scored = [];
    for (var i = 0; i < indexData.length; i++) {
      var item = indexData[i];
      var titleL = item.title.toLowerCase();
      var hay = (item.title + " " + item.section + " " + item.keywords).toLowerCase();
      var ok = true;
      var score = 0;
      for (var t = 0; t < terms.length; t++) {
        if (hay.indexOf(terms[t]) === -1) {
          ok = false;
          break;
        }
        if (titleL.indexOf(terms[t]) !== -1) score += 10;
        else score += 2;
      }
      if (ok) scored.push({ item: item, score: score });
    }
    scored.sort(function (a, b) {
      return b.score - a.score;
    });
    var top = scored.slice(0, 14);
    searchStatus.textContent =
      top.length === 0
        ? "No matching pages or sections."
        : top.length + (top.length === 1 ? " result" : " results");

    searchResults.innerHTML = "";
    top.forEach(function (entry, idx) {
      var li = document.createElement("li");
      var a = document.createElement("a");
      a.href = root + entry.item.url;
      if (idx === 0) {
        a.className = "selected";
        selectedIdx = 0;
      }
      var titleSpan = document.createElement("span");
      titleSpan.className = "search-res-title";
      titleSpan.textContent = entry.item.title;
      var metaSpan = document.createElement("span");
      metaSpan.className = "search-res-meta";
      metaSpan.textContent = entry.item.section;
      var snipSpan = document.createElement("span");
      snipSpan.className = "search-res-snippet";
      snipSpan.textContent = entry.item.snippet;
      a.appendChild(titleSpan);
      a.appendChild(metaSpan);
      a.appendChild(snipSpan);
      a.addEventListener("click", function () {
        if (searchDialog) searchDialog.close();
      });
      li.appendChild(a);
      searchResults.appendChild(li);
    });
  }

  if (openSearchBtn) {
    openSearchBtn.addEventListener("click", openSearch);
  }

  if (searchInput) {
    searchInput.addEventListener("input", function () {
      loadSearchIndex().then(function () {
        renderSearch(searchInput.value);
      });
    });

    searchInput.addEventListener("keydown", function (e) {
      var links = searchResults ? searchResults.querySelectorAll("a") : [];
      if (links.length === 0) return;
      if (e.key === "ArrowDown") {
        e.preventDefault();
        selectedIdx = (selectedIdx + 1) % links.length;
      } else if (e.key === "ArrowUp") {
        e.preventDefault();
        selectedIdx = (selectedIdx - 1 + links.length) % links.length;
      } else if (e.key === "Enter" && selectedIdx >= 0 && links[selectedIdx]) {
        e.preventDefault();
        links[selectedIdx].click();
        return;
      } else {
        return;
      }
      links.forEach(function (a, i) {
        a.classList.toggle("selected", i === selectedIdx);
      });
      if (links[selectedIdx]) {
        links[selectedIdx].scrollIntoView({ block: "nearest" });
      }
    });
  }

  document.addEventListener("keydown", function (e) {
    var tag = (e.target && e.target.tagName) || "";
    var typing = tag === "INPUT" || tag === "TEXTAREA" || e.target.isContentEditable;
    if ((e.metaKey || e.ctrlKey) && e.key.toLowerCase() === "k") {
      e.preventDefault();
      openSearch();
    } else if (!typing && e.key === "/") {
      e.preventDefault();
      openSearch();
    }
  });

  // 6. Right-rail TOC scrollspy
  var tocLinks = Array.prototype.slice.call(
    document.querySelectorAll(".toc-nav .toc-list a")
  );
  if (tocLinks.length > 0 && "IntersectionObserver" in window) {
    var linkById = {};
    var targets = [];
    tocLinks.forEach(function (a) {
      var id = (a.getAttribute("href") || "").replace(/^#/, "");
      var el = document.getElementById(id);
      if (el) {
        linkById[id] = a;
        targets.push(el);
      }
    });
    var observer = new IntersectionObserver(
      function (entries) {
        entries.forEach(function (entry) {
          if (entry.isIntersecting) {
            tocLinks.forEach(function (l) {
              l.classList.remove("active");
            });
            var active = linkById[entry.target.id];
            if (active) active.classList.add("active");
          }
        });
      },
      { rootMargin: "-80px 0px -70% 0px" }
    );
    targets.forEach(function (t) {
      observer.observe(t);
    });
  }

  // 7. Service Worker + freshness check
  if ("serviceWorker" in navigator) {
    window.addEventListener("load", function () {
      navigator.serviceWorker.register(root + "sw.js").catch(function () {});
    });
  }
  if (currentBuild) {
    fetch(root + "version.json", { cache: "no-store" })
      .then(function (r) {
        return r.ok ? r.json() : null;
      })
      .then(function (data) {
        if (data && data.build && data.build !== currentBuild) {
          if (!sessionStorage.getItem("cowsh-reloaded-" + data.build)) {
            sessionStorage.setItem("cowsh-reloaded-" + data.build, "1");
            location.reload();
          }
        }
      })
      .catch(function () {});
  }

  // 8. Click-to-zoom lightbox for article screenshots
  var articleImgs = document.querySelectorAll(".article-body img");
  if (articleImgs.length) {
    var lb = document.createElement("div");
    lb.className = "img-lightbox";
    lb.hidden = true;
    lb.setAttribute("role", "dialog");
    lb.setAttribute("aria-modal", "true");
    var lbImg = document.createElement("img");
    var lbCap = document.createElement("div");
    lbCap.className = "img-lightbox-caption";
    lb.appendChild(lbImg);
    lb.appendChild(lbCap);
    document.body.appendChild(lb);

    function closeLightbox() {
      lb.hidden = true;
      lbImg.removeAttribute("src");
    }
    lb.addEventListener("click", closeLightbox);
    document.addEventListener("keydown", function (e) {
      if (e.key === "Escape" && !lb.hidden) closeLightbox();
    });
    articleImgs.forEach(function (img) {
      img.addEventListener("click", function () {
        lbImg.src = img.currentSrc || img.src;
        lbImg.alt = img.alt || "";
        lbCap.textContent = img.alt || "";
        lb.hidden = false;
      });
    });
  }
})();
