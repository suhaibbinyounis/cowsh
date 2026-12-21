import crypto from "node:crypto";
import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { Marked } from "marked";
import { SITE, CATEGORIES, ALL_PAGES, LEGACY_REDIRECTS } from "./site.config.mjs";
import { renderDiagram } from "./diagrams.mjs";

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const CONTENT_DIR = path.join(__dirname, "content");
const ASSETS_DIR = path.join(__dirname, "assets");
const DIST_DIR = path.join(__dirname, "dist");

const ANALYTICS_HEAD_HTML = `  <script async src="https://www.googletagmanager.com/gtm.js?id=GTM-57SJ7WR9"></script>
  <script>
    window.dataLayer = window.dataLayer || [];
    function gtag(){dataLayer.push(arguments);}
    gtag('js', new Date());
  </script>
  <script type="text/javascript">
    (function(c,l,a,r,i,t,y){
        c[a]=c[a]||function(){(c[a].q=c[a].q||[]).push(arguments)};
        t=l.createElement(r);t.async=1;t.src="https://www.clarity.ms/tag/"+i;
        y=l.getElementsByTagName(r)[0];y.parentNode.insertBefore(t,y);
    })(window, document, "clarity", "script", "zst3nn60x4");
  </script>`;

function shortHash(data) {
  return crypto.createHash("sha256").update(data).digest("hex").slice(0, 10);
}

function escapeHtml(str) {
  return String(str)
    .replaceAll("&", "&amp;")
    .replaceAll("<", "&lt;")
    .replaceAll(">", "&gt;")
    .replaceAll('"', "&quot;")
    .replaceAll("'", "&#39;");
}

function stripTags(html) {
  return html.replace(/<[^>]+>/g, "");
}

function slugify(text, seen) {
  const base =
    text
      .toLowerCase()
      .replace(/<[^>]+>/g, "")
      .replace(/&[a-z0-9#]+;/gi, "")
      .replace(/[^a-z0-9]+/g, "-")
      .replace(/^-+|-+$/g, "") || "section";
  const count = seen.get(base) || 0;
  seen.set(base, count + 1);
  return count === 0 ? base : `${base}-${count + 1}`;
}

function parseFrontmatter(raw) {
  const match = raw.match(/^---\r?\n([\s\S]*?)\r?\n---\r?\n([\s\S]*)$/);
  if (!match) {
    return { meta: {}, body: raw };
  }
  const [, fmText, body] = match;
  const meta = {};
  let currentKey = null;
  for (const line of fmText.split(/\r?\n/)) {
    if (!line.trim() || line.trim().startsWith("#")) continue;
    const listMatch = line.match(/^\s+-\s+(.*)$/);
    if (listMatch && currentKey) {
      if (!Array.isArray(meta[currentKey])) meta[currentKey] = [];
      meta[currentKey].push(listMatch[1].trim().replace(/^["']|["']$/g, ""));
      continue;
    }
    const kv = line.match(/^([a-zA-Z0-9_]+):\s*(.*)$/);
    if (kv) {
      currentKey = kv[1];
      const val = kv[2].trim();
      if (!val) {
        meta[currentKey] = [];
      } else if (val.startsWith("[") && val.endsWith("]")) {
        meta[currentKey] = val
          .slice(1, -1)
          .split(",")
          .map((s) => s.trim().replace(/^["']|["']$/g, ""))
          .filter(Boolean);
      } else {
        meta[currentKey] = val.replace(/^["']|["']$/g, "");
      }
    }
  }
  return { meta, body };
}

function highlightCode(rawCode, lang) {
  const cleanLang = (lang || "text").toLowerCase();
  if (
    !["bash", "sh", "zsh", "shell", "rust", "rs", "json", "toml", "yaml", "yml", "dockerfile", "cowfile"].includes(
      cleanLang
    )
  ) {
    return escapeHtml(rawCode);
  }

  const lines = rawCode.split("\n");
  return lines
    .map((line) => highlightLine(line, cleanLang))
    .join("\n");
}

function highlightLine(line, lang) {
  const rustKw =
    /^(pub|fn|let|mut|const|struct|enum|impl|use|mod|crate|if|else|match|for|while|loop|return|unsafe|extern|as|in|where|self|Self|true|false|Some|None|Ok|Err)\b/;
  const shKw = /^(export|if|then|else|fi|for|do|done|while|case|esac|in|function|trap)\b/;
  const cowfileKw = /^(FROM|NAME|ARG|MEMORY|CPUS|DISK|NET|RUN|COPY|ENV|WORKDIR|MATRIX|CMD|ENTRYPOINT|LABEL|EXPOSE|USER|VOLUME|STOPSIGNAL|SHELL|HEALTHCHECK)\b/;

  let out = "";
  let i = 0;
  while (i < line.length) {
    if (
      (["bash", "sh", "zsh", "shell", "toml", "yaml", "yml", "dockerfile", "cowfile"].includes(lang) &&
        line[i] === "#" &&
        (i === 0 || /\s/.test(line[i - 1]))) ||
      (["rust", "rs"].includes(lang) && line.slice(i, i + 2) === "//")
    ) {
      out += `<span class="tok-comment">${escapeHtml(line.slice(i))}</span>`;
      break;
    }

    if (line[i] === '"' || (line[i] === "'" && !["rust", "rs"].includes(lang))) {
      const q = line[i];
      let j = i + 1;
      while (j < line.length) {
        if (line[j] === "\\" && j + 1 < line.length) {
          j += 2;
          continue;
        }
        if (line[j] === q) {
          j++;
          break;
        }
        j++;
      }
      out += `<span class="tok-str">${escapeHtml(line.slice(i, j))}</span>`;
      i = j;
      continue;
    }

    const hexMatch = line.slice(i).match(/^0x[0-9a-fA-F_]+/);
    if (hexMatch && (i === 0 || !/[a-zA-Z0-9_]/.test(line[i - 1]))) {
      out += `<span class="tok-num">${escapeHtml(hexMatch[0])}</span>`;
      i += hexMatch[0].length;
      continue;
    }

    if (["bash", "sh", "zsh", "shell"].includes(lang)) {
      const envMatch = line.slice(i).match(/^(COWSH_[A-Z0-9_]+|\$COWSH_[A-Z0-9_]+|\$HOME|\$\{[^}]+\})/);
      if (envMatch && (i === 0 || !/[a-zA-Z0-9_]/.test(line[i - 1]))) {
        out += `<span class="tok-var">${escapeHtml(envMatch[0])}</span>`;
        i += envMatch[0].length;
        continue;
      }
      const flagMatch = line.slice(i).match(/^--?[a-zA-Z0-9][-a-zA-Z0-9_]*/);
      if (flagMatch && (i === 0 || /\s/.test(line[i - 1]))) {
        out += `<span class="tok-flag">${escapeHtml(flagMatch[0])}</span>`;
        i += flagMatch[0].length;
        continue;
      }
    }

    const kwRegex = ["rust", "rs"].includes(lang)
      ? rustKw
      : ["dockerfile", "cowfile"].includes(lang)
        ? cowfileKw
        : ["bash", "sh", "zsh", "shell"].includes(lang)
          ? shKw
          : null;
    if (kwRegex && (i === 0 || !/[a-zA-Z0-9_]/.test(line[i - 1]))) {
      const kwMatch = line.slice(i).match(kwRegex);
      if (kwMatch) {
        out += `<span class="tok-kw">${escapeHtml(kwMatch[0])}</span>`;
        i += kwMatch[0].length;
        continue;
      }
    }

    out += escapeHtml(line[i]);
    i++;
  }
  return out;
}

function pageUrl(targetSlug, rootPrefix) {
  if (targetSlug === "index") return rootPrefix;
  return `${rootPrefix}${targetSlug}/`;
}

function rewriteHref(href, rootPrefix) {
  if (!href) return href;
  if (/^(https?:|mailto:|tel:|#)/i.test(href)) return href;
  const hashIdx = href.indexOf("#");
  const pathPart = hashIdx === -1 ? href : href.slice(0, hashIdx);
  const hashPart = hashIdx === -1 ? "" : href.slice(hashIdx);
  if (pathPart.endsWith(".md")) {
    const cleanSlug = pathPart.replace(/^\.\//, "").replace(/\.md$/, "");
    return `${pageUrl(cleanSlug, rootPrefix)}${hashPart}`;
  }
  return href;
}

function renderPortalGrid(rootPrefix) {
  const cards = CATEGORIES.map((cat) => {
    const items = cat.pages
      .map(
        (p) =>
          `<li><a href="${pageUrl(p.slug, rootPrefix)}"><strong>${escapeHtml(
            p.navLabel
          )}</strong><span>${escapeHtml(p.summary)}</span></a></li>`
      )
      .join("");
    return `<section class="portal-card" aria-labelledby="cat-${cat.id}">
      <h3 id="cat-${cat.id}">${escapeHtml(cat.label)}</h3>
      <ul>${items}</ul>
    </section>`;
  }).join("");
  return `<div class="portal-grid">${cards}</div>`;
}

function renderHomeHero(rootPrefix) {
  return `<section class="home-hero" aria-labelledby="top">
    <div class="hero-brand-row">
      <img class="hero-logo" src="${rootPrefix}assets/logo-128.png" alt="cowsh official logo" width="58" height="58" decoding="async">
      <div class="hero-eyebrow" style="margin-bottom:0">
        <span class="hero-pill">v${escapeHtml(SITE.version)}</span>
        <span>Apple Silicon · macOS 15+ · Linux ${escapeHtml(SITE.kernelVersion)}</span>
      </div>
    </div>
    <h1 id="top">Run Linux on your Mac.<br>Use it like it's part of macOS.</h1>
    <p class="hero-lead">Install Linux desktop apps straight into /Applications and open them from Spotlight. Run real Linux terminals and fresh, isolated environments in milliseconds. No separate Linux computer, no Docker Desktop, no XQuartz, no root.</p>
    <div class="hero-install" data-install-tabs>
      <div class="install-tabs" role="tablist" aria-label="Installation method">
        <button type="button" role="tab" class="install-tab active" aria-selected="true" data-tab="dmg">macOS App (.dmg)</button>
        <button type="button" role="tab" class="install-tab" aria-selected="false" data-tab="cargo">Cargo</button>
        <button type="button" role="tab" class="install-tab" aria-selected="false" data-tab="brew">Homebrew</button>
        <button type="button" role="tab" class="install-tab" aria-selected="false" data-tab="script">Shell Script</button>
      </div>
      <div class="install-cmd-row">
        <code class="install-cmd" data-install-cmd>Open Cowsh-darwin-arm64.dmg → drag Cowsh.app to Applications (no Rust needed)</code>
        <button type="button" class="copy-btn install-copy" data-copy-install style="display:none">Copy</button>
        <a class="copy-btn install-copy" data-dmg-link href="${escapeHtml(SITE.repoUrl)}/releases" target="_blank" rel="noopener noreferrer">Download .dmg</a>
      </div>
    </div>
    <div class="hero-actions">
      <a class="btn-primary" href="${escapeHtml(SITE.repoUrl)}/releases" target="_blank" rel="noopener noreferrer">Download Cowsh.dmg (v${escapeHtml(SITE.version)})</a>
      <a class="btn-secondary" href="${pageUrl("install", rootPrefix)}">Install &amp; .dmg Instructions</a>
      <a class="btn-secondary" href="${pageUrl("linux-apps", rootPrefix)}">Linux Apps on Mac</a>
      <a class="btn-ghost" href="${escapeHtml(SITE.repoUrl)}" target="_blank" rel="noopener noreferrer">GitHub</a>
    </div>
  </section>`;
}

function renderFooterSitemap(rootPrefix) {
  const cols = CATEGORIES.map((cat) => {
    const links = cat.pages
      .map(
        (p) =>
          `<li><a href="${pageUrl(p.slug, rootPrefix)}">${escapeHtml(p.navLabel)}</a></li>`
      )
      .join("");
    return `<div class="footer-col">
      <p class="footer-col-title">${escapeHtml(cat.label)}</p>
      <ul>${links}</ul>
    </div>`;
  }).join("");
  return `<nav class="footer-sitemap" aria-label="Documentation sitemap">${cols}</nav>`;
}

function compileMarkdownPage(pageMeta, rootPrefix) {
  const mdPath = path.join(CONTENT_DIR, `${pageMeta.slug}.md`);
  if (!fs.existsSync(mdPath)) {
    throw new Error(`Missing wiki content file: ${mdPath}`);
  }
  const raw = fs.readFileSync(mdPath, "utf8");
  const { meta, body } = parseFrontmatter(raw);
  const title = meta.title || pageMeta.title;
  const subtitle = meta.subtitle || pageMeta.summary;

  const headings = [];
  const seenIds = new Map([
    ["top", 1],
    ["main-content", 1],
    ["search-dialog", 1],
    ["nav-dialog", 1],
  ]);
  const calloutLabels = {
    NOTE: { cls: "note", label: "Note" },
    TIP: { cls: "tip", label: "Tip" },
    IMPORTANT: { cls: "important", label: "Important" },
    WARNING: { cls: "warning", label: "Warning" },
    CAUTION: { cls: "caution", label: "Caution" },
  };

  const md = new Marked({ gfm: true, breaks: false });
  const parser = md;
  const renderer = {
    heading(token) {
      const innerHtml = this.parser.parseInline(token.tokens);
      const plainText = stripTags(innerHtml).trim();
      const depth = token.depth === 1 ? 2 : token.depth;
      const id = slugify(plainText, seenIds);
      headings.push({
        id,
        text: plainText,
        depth,
        snippetText: plainText,
      });
      return `<h${depth} id="${id}">${innerHtml}<a class="heading-anchor" href="#${id}" aria-label="Direct link to ${escapeHtml(plainText)}">#</a></h${depth}>\n`;
    },

    link(token) {
      const inner = this.parser.parseInline(token.tokens);
      const href = rewriteHref(token.href, rootPrefix);
      const titleAttr = token.title ? ` title="${escapeHtml(token.title)}"` : "";
      const isExternal = /^https?:\/\//i.test(href);
      const extAttrs = isExternal ? ` target="_blank" rel="noopener noreferrer"` : "";
      return `<a href="${escapeHtml(href)}"${titleAttr}${extAttrs}>${inner}</a>`;
    },

    blockquote(token) {
      const innerHtml = this.parser.parse(token.tokens);
      const m = innerHtml.match(/^<p>\s*\[!(NOTE|TIP|IMPORTANT|WARNING|CAUTION)\]\s*([\s\S]*)$/i);
      if (m) {
        const kind = m[1].toUpperCase();
        const cfg = calloutLabels[kind];
        const rest = m[2].replace(/^<br\s*\/?>\s*/i, "");
        const bodyHtml = rest.startsWith("</p>") ? rest.slice(4) : `<p>${rest}`;
        return `<div class="callout callout-${cfg.cls}" role="note">
          <p class="callout-title">${cfg.label}</p>
          <div class="callout-body">${bodyHtml}</div>
        </div>\n`;
      }
      return `<blockquote>\n${innerHtml}</blockquote>\n`;
    },

    code(token) {
      const lang = (token.lang || "text").trim() || "text";
      const safeLang = escapeHtml(lang);
      const highlighted = highlightCode(token.text, lang);
      return `<figure class="code-block">
        <div class="code-bar">
          <span class="code-lang">${safeLang}</span>
          <button type="button" class="copy-btn" data-copy>Copy</button>
        </div>
        <pre tabindex="0" role="region" aria-label="${safeLang} code snippet"><code class="language-${safeLang}">${highlighted}</code></pre>
      </figure>\n`;
    },

    table(token) {
      const colLabels = token.header.map((cell) =>
        stripTags(this.parser.parseInline(cell.tokens)).trim()
      );
      const ths = token.header
        .map((cell, idx) => {
          const align = token.align[idx] ? ` style="text-align:${token.align[idx]}"` : "";
          return `<th scope="col"${align}>${this.parser.parseInline(cell.tokens)}</th>`;
        })
        .join("");
      const trs = token.rows
        .map((row) => {
          const tds = row
            .map((cell, idx) => {
              const align = token.align[idx] ? ` style="text-align:${token.align[idx]}"` : "";
              const label = escapeHtml(colLabels[idx] || "");
              return `<td data-label="${label}"${align}>${this.parser.parseInline(cell.tokens)}</td>`;
            })
            .join("");
          return `<tr>${tds}</tr>`;
        })
        .join("\n");
      const tableSummary = escapeHtml(colLabels.slice(0, 3).join(", ") || "Data table");
      return `<div class="table-wrap" tabindex="0" role="region" aria-label="${tableSummary}">
        <table>
          <thead><tr>${ths}</tr></thead>
          <tbody>${trs}</tbody>
        </table>
      </div>\n`;
    },
  };

  md.use({ renderer });
  let htmlBody = parser.parse(body);

  htmlBody = htmlBody.replace(/<p>\{\{stats-hero\}\}<\/p>/g, () =>
    renderDiagram("stats-hero", rootPrefix)
  );
  htmlBody = htmlBody.replace(/<p>\{\{feature-grid\}\}<\/p>/g, () =>
    renderDiagram("feature-grid", rootPrefix)
  );
  htmlBody = htmlBody.replace(/<p>\{\{diagram:([a-z0-9-]+)\}\}<\/p>/g, (_, name) =>
    renderDiagram(name, rootPrefix)
  );
  htmlBody = htmlBody.replace(/<p>\{\{category-portal\}\}<\/p>/g, () =>
    renderPortalGrid(rootPrefix)
  );

  // Extract section text cleanly for full-text search indexing
  const sectionTextById = new Map();
  const hRegex = /<h[234]\s+id="([^"]+)"[^>]*>[\s\S]*?<\/h[234]>/g;
  const matches = [...htmlBody.matchAll(hRegex)];
  for (let i = 0; i < matches.length; i++) {
    const start = matches[i].index + matches[i][0].length;
    const end = i + 1 < matches.length ? matches[i + 1].index : htmlBody.length;
    const rawSlice = stripTags(htmlBody.slice(start, end))
      .replace(/\s+/g, " ")
      .trim();
    sectionTextById.set(matches[i][1], rawSlice.slice(0, 600));
  }

  // Build search snippets indexed per section
  const searchEntries = [
    {
      title,
      section: pageMeta.categoryLabel,
      url: pageUrl(pageMeta.slug, ""),
      snippet: subtitle,
      keywords: [pageMeta.categoryLabel, pageMeta.slug, ...(meta.keywords || [])].join(" "),
    },
  ];
  for (const h of headings.filter((h) => h.depth <= 3)) {
    const bodyText = sectionTextById.get(h.id) || h.snippetText;
    const preview = bodyText.length > 120 ? `${bodyText.slice(0, 117)}...` : bodyText;
    searchEntries.push({
      title: `${title} / ${h.text}`,
      section: pageMeta.categoryLabel,
      url: `${pageUrl(pageMeta.slug, "")}#${h.id}`,
      snippet: preview || h.snippetText,
      keywords: `${title} ${h.text} ${pageMeta.categoryLabel} ${bodyText}`,
    });
  }

  return {
    meta,
    title,
    subtitle,
    headings,
    htmlBody,
    searchEntries,
  };
}

function renderSidebarNav(currentSlug, rootPrefix, idPrefix) {
  return CATEGORIES.map((cat) => {
    const links = cat.pages
      .map((p) => {
        const active = p.slug === currentSlug;
        return `<li><a href="${pageUrl(p.slug, rootPrefix)}"${
          active ? ' aria-current="page" class="active"' : ""
        }>${escapeHtml(p.navLabel)}</a></li>`;
      })
      .join("");
    return `<div class="nav-section">
      <p class="nav-heading" id="${idPrefix}-${cat.id}">${escapeHtml(cat.label)}</p>
      <ul aria-labelledby="${idPrefix}-${cat.id}">${links}</ul>
    </div>`;
  }).join("");
}

function renderTocList(headings) {
  const tocItems = headings.filter((h) => h.depth === 2 || h.depth === 3);
  if (tocItems.length === 0) return "";
  return `<ol class="toc-list">${tocItems
    .map(
      (h) =>
        `<li class="toc-d${h.depth}"><a href="#${h.id}">${escapeHtml(h.text)}</a></li>`
    )
    .join("")}</ol>`;
}

function renderMetaBar(meta) {
  const pills = [];
  if (meta.applies_to) pills.push(["Applies to", meta.applies_to]);
  if (meta.platform) pills.push(["Target", meta.platform]);
  if (meta.protocol) pills.push(["Protocols", meta.protocol]);
  if (meta.crates) pills.push(["Source", meta.crates]);
  if (pills.length === 0) return "";

  const items = pills
    .map(
      ([k, v]) =>
        `<div class="meta-item"><dt>${escapeHtml(k)}</dt><dd>${escapeHtml(v)}</dd></div>`
    )
    .join("");
  return `<dl class="meta-strip" aria-label="Technical scope">${items}</dl>`;
}

function renderRelatedLinks(meta, rootPrefix) {
  if (!Array.isArray(meta.related) || meta.related.length === 0) return "";
  const items = meta.related
    .map((item) => {
      const [slug, label] = item.split("|").map((s) => s.trim());
      const page = ALL_PAGES.find((p) => p.slug === slug);
      const text = label || page?.navLabel || slug;
      return `<li><a href="${pageUrl(slug, rootPrefix)}">${escapeHtml(text)}</a></li>`;
    })
    .join("");
  return `<section class="related-bar" aria-label="Related guides">
    <p class="related-title">Related Guides</p>
    <ul>${items}</ul>
  </section>`;
}

function renderJsonLd({ pageMeta, title, subtitle, canonicalUrl, origin, ogImageUrl, lastmod, keywordsStr }) {
  const authorObj = {
    "@id": SITE.authorId,
    "@type": "Person",
    name: SITE.author,
    url: SITE.authorUrl,
    sameAs: SITE.authorSameAs,
  };
  const graph = [];
  if (pageMeta.slug === "index") {
    graph.push(
      {
        "@type": "WebSite",
        "@id": `${origin}/#website`,
        name: SITE.name,
        alternateName: "cowsh",
        url: `${origin}/`,
        description: subtitle,
        inLanguage: "en",
        publisher: authorObj,
      },
      {
        "@type": "SoftwareApplication",
        "@id": `${origin}/#software`,
        name: "cowsh",
        applicationCategory: "DeveloperApplication",
        applicationSubCategory: "Virtualization / MicroVM",
        operatingSystem: "macOS 15.0+ (Apple Silicon)",
        softwareRequirements: "Apple Silicon Mac (arm64), macOS 15.0+, APFS",
        softwareVersion: SITE.version,
        description: subtitle,
        url: `${origin}/`,
        downloadUrl: SITE.repoUrl,
        installUrl: `${origin}/install/`,
        codeRepository: SITE.repoUrl,
        programmingLanguage: "Rust",
        offers: {
          "@type": "Offer",
          price: "0",
          priceCurrency: "USD",
        },
        featureList: [
          "Install Linux desktop apps straight into macOS /Applications with native Cocoa windows, Retina 2x HiDPI, fullscreen, and audio",
          "Run real ARM64 Linux in lightweight hardware-virtualized microVMs on Apple Silicon Hypervisor.framework",
          "Snapshot-restored Copy-on-Write memory and APFS-cloned ext4 disks with disposable or persistent environments",
          "Live macOS folder mounts (virtio-fs), CLI shims on macOS PATH, and one-command IDE Remote-SSH",
          "Cowfile and Dockerfile builds plus parallel multi-distro testing via cowsh matrix",
          "Programmable Rust, Python, and TypeScript SDKs plus a built-in JSON-RPC 2.0 MCP server",
        ],
        license: "https://www.apache.org/licenses/LICENSE-2.0",
        image: ogImageUrl,
        logo: `${origin}/assets/logo.png`,
        author: authorObj,
      },
      {
        "@type": "SoftwareSourceCode",
        "@id": `${origin}/#source`,
        name: "cowsh",
        codeRepository: SITE.repoUrl,
        programmingLanguage: "Rust",
        runtimePlatform: "Apple Silicon macOS (Hypervisor.framework)",
        version: SITE.version,
        author: authorObj,
      },
      {
        "@type": "FAQPage",
        "@id": `${origin}/#faq`,
        mainEntity: [
          {
            "@type": "Question",
            name: "Can I install Linux desktop apps on my Mac with cowsh?",
            acceptedAnswer: {
              "@type": "Answer",
              text: "Yes. Run cowsh apt install, cowsh apk install, cowsh dnf install, or cowsh flatpak install. cowsh installs the Linux app, extracts its icon into /Applications, and opens it as a native macOS window from Spotlight or Finder with Retina 2x graphics and audio.",
            },
          },
          {
            "@type": "Question",
            name: "How is cowsh different from Docker or traditional VM software?",
            acceptedAnswer: {
              "@type": "Answer",
              text: "Docker runs applications in containers sharing one Linux kernel, and traditional VM software asks you to manage a separate desktop operating system. cowsh integrates real ARM64 Linux directly into macOS: Linux desktop apps open like Mac apps, and commands or workflows run in fast, dedicated microVMs with disposable or persistent state.",
            },
          },
          {
            "@type": "Question",
            name: "Does cowsh require root privileges, XQuartz, or a background daemon?",
            acceptedAnswer: {
              "@type": "Answer",
              text: "No. cowsh runs completely unprivileged on Apple Silicon macOS 15+ using Apple's Hypervisor.framework, a built-in pure-Rust Wayland-to-macOS GUI bridge, APFS clones, and user-space networking. No Docker Desktop, XQuartz, PulseAudio, or background daemon is required.",
            },
          },
          {
            "@type": "Question",
            name: "Can I embed cowsh inside a Rust, Python, or TypeScript app or AI agent?",
            acceptedAnswer: {
              "@type": "Answer",
              text: "Yes. Add cowsh-sdk = 0.10 in Rust (or use the zero-dependency Python and TypeScript SDKs in sdks/) for programmatic snapshot execution, 2.3 ms PoolClient dispatch, Cowfile builds, and parallel matrix runs. For AI agents like Claude Desktop or Cursor, run cowsh mcp for a ready-to-use JSON-RPC 2.0 MCP server.",
            },
          },
        ],
      }
    );
  } else {
    graph.push(
      {
        "@type": "TechArticle",
        "@id": `${canonicalUrl}#article`,
        headline: title,
        description: subtitle,
        url: canonicalUrl,
        mainEntityOfPage: canonicalUrl,
        articleSection: pageMeta.categoryLabel,
        keywords: keywordsStr || undefined,
        dateModified: lastmod,
        author: authorObj,
        publisher: authorObj,
        isPartOf: { "@id": `${origin}/#website` },
        about: { "@id": `${origin}/#software` },
        image: ogImageUrl,
        inLanguage: "en",
      },
      {
        "@type": "BreadcrumbList",
        itemListElement: [
          { "@type": "ListItem", position: 1, name: SITE.name, item: `${origin}/` },
          { "@type": "ListItem", position: 2, name: title, item: canonicalUrl },
        ],
      }
    );
    if (pageMeta.slug === "install") {
      graph.push({
        "@type": "HowTo",
        name: "Install cowsh on Apple Silicon macOS",
        description: subtitle,
        step: [
          {
            "@type": "HowToStep",
            name: "Install the cowsh binary",
            text: "Run cargo install cowsh (or brew install suhaibbinyounis/tap/cowsh).",
          },
          {
            "@type": "HowToStep",
            name: "Verify hypervisor support and entitlements",
            text: "Run cowsh doctor to confirm Apple Silicon Hypervisor.framework support and base Linux 6.12.11 kernel setup.",
          },
          {
            "@type": "HowToStep",
            name: "Run your first isolated Linux microVM",
            text: "Execute cowsh -c \"uname -a\" to boot and run a command inside an ephemeral ARM64 Linux microVM.",
          },
        ],
      });
    }
  }
  const safeJson = JSON.stringify({ "@context": "https://schema.org", "@graph": graph }).replaceAll(
    "<",
    "\\u003c"
  );
  return `<script type="application/ld+json">${safeJson}</script>`;
}

function renderPageHtml({
  pageMeta,
  compiled,
  prevPage,
  nextPage,
  rootPrefix,
  lastmod,
  styleAsset,
  scriptAsset,
  searchIndexAsset,
  buildId,
}) {
  const { meta, title, subtitle, headings, htmlBody } = compiled;
  const isHome = pageMeta.slug === "index";
  const origin = SITE.defaultOrigin.replace(/\/$/, "");
  const fullTitle = isHome
    ? `${SITE.shortName} | Real Linux on your Mac`
    : `${title} | ${SITE.shortName} Docs`;
  const canonicalUrl = `${origin}/${isHome ? "" : `${pageMeta.slug}/`}`;
  const ogImageUrl = `${origin}/assets/og-image.png`;
  const ogType = isHome ? "website" : "article";
  const keywordsStr = Array.isArray(meta.keywords) ? meta.keywords.join(", ") : "";
  const jsonLdTag = renderJsonLd({
    pageMeta,
    title,
    subtitle,
    canonicalUrl,
    origin,
    ogImageUrl,
    lastmod,
    keywordsStr,
  });
  const tocHtml = renderTocList(headings);
  const relatedHtml = isHome ? "" : renderRelatedLinks(meta, rootPrefix);
  const sourceDocUrl = `${SITE.repoUrl}/blob/main/wiki/content/${pageMeta.slug}.md`;

  const inlineTocHtml =
    !isHome && tocHtml
      ? `<details class="inline-toc">
          <summary>On this page (${headings.filter((h) => h.depth === 2 || h.depth === 3).length})</summary>
          <nav aria-label="Article contents">${tocHtml}</nav>
        </details>`
      : "";

  const articleHeaderHtml = isHome
    ? renderHomeHero(rootPrefix)
    : `<div class="article-header">
        <p class="article-kicker">${escapeHtml(pageMeta.categoryLabel)}</p>
        <h1 id="top">${escapeHtml(title)}</h1>
        <p class="article-lead">${escapeHtml(subtitle)}</p>
      </div>`;

  const pagerHtml =
    prevPage || nextPage
      ? `<nav class="page-pager" aria-label="Article sequence navigation">
          <div class="pager-prev">${
            prevPage
              ? `<a href="${pageUrl(prevPage.slug, rootPrefix)}"><span class="pager-dir">Previous</span><strong>${escapeHtml(
                  prevPage.navLabel
                )}</strong></a>`
              : ""
          }</div>
          <div class="pager-next">${
            nextPage
              ? `<a href="${pageUrl(nextPage.slug, rootPrefix)}"><span class="pager-dir">Next</span><strong>${escapeHtml(
                  nextPage.navLabel
                )}</strong></a>`
              : ""
          }</div>
        </nav>`
      : "";

  const topNavLinks = [
    { slug: "install", label: "Install" },
    { slug: "distros-and-cowfile", label: "Guides" },
    { slug: "cli", label: "CLI" },
    { slug: "sdk", label: "SDK" },
    { slug: "architecture", label: "Architecture" },
  ]
    .map((item) => {
      const active =
        pageMeta.slug === item.slug ||
        (item.slug === "distros-and-cowfile" && pageMeta.categoryId === "guides");
      return `<a href="${pageUrl(item.slug, rootPrefix)}"${
        active ? ' class="top-nav-link active"' : ' class="top-nav-link"'
      }>${item.label}</a>`;
    })
    .join("");

  return `<!DOCTYPE html>
<html lang="en" data-root="${escapeHtml(rootPrefix)}" data-build="${escapeHtml(buildId)}" data-search-index="${escapeHtml(`${rootPrefix}${searchIndexAsset}`)}">
<head>
  <meta charset="utf-8">
  <meta name="viewport" content="width=device-width, initial-scale=1">
  <meta name="color-scheme" content="dark light">
  <title>${escapeHtml(fullTitle)}</title>
  <meta name="description" content="${escapeHtml(subtitle)}">
  ${keywordsStr ? `<meta name="keywords" content="${escapeHtml(keywordsStr)}">` : ""}
  <meta name="author" content="${escapeHtml(SITE.author)}">
  <meta name="application-name" content="${escapeHtml(SITE.shortName)}">
  <meta name="robots" content="index, follow, max-image-preview:large, max-snippet:-1, max-video-preview:-1">
  <meta name="theme-color" content="#090d14" media="(prefers-color-scheme: dark)">
  <meta name="theme-color" content="#ffffff" media="(prefers-color-scheme: light)">
  <link rel="canonical" href="${escapeHtml(canonicalUrl)}">
  <link rel="sitemap" type="application/xml" title="Sitemap" href="${escapeHtml(origin)}/sitemap.xml">
  <link rel="alternate" type="text/plain" title="LLMs.txt" href="${escapeHtml(origin)}/llms.txt">
  <link rel="icon" href="${rootPrefix}favicon.ico" sizes="any">
  <link rel="icon" type="image/png" sizes="32x32" href="${rootPrefix}assets/favicon-32x32.png">
  <link rel="icon" type="image/png" sizes="512x512" href="${rootPrefix}assets/logo.png">
  <link rel="apple-touch-icon" sizes="180x180" href="${rootPrefix}assets/apple-touch-icon.png">
  <link rel="manifest" href="${rootPrefix}assets/site.webmanifest">
  <meta property="og:type" content="${ogType}">
  <meta property="og:site_name" content="${escapeHtml(SITE.name)}">
  <meta property="og:locale" content="en_US">
  <meta property="og:title" content="${escapeHtml(fullTitle)}">
  <meta property="og:description" content="${escapeHtml(subtitle)}">
  <meta property="og:url" content="${escapeHtml(canonicalUrl)}">
  <meta property="og:image" content="${escapeHtml(ogImageUrl)}">
  <meta property="og:image:type" content="image/png">
  <meta property="og:image:width" content="1200">
  <meta property="og:image:height" content="630">
  <meta property="og:image:alt" content="cowsh: Real Linux on your Mac">
  ${!isHome ? `<meta property="article:modified_time" content="${escapeHtml(lastmod)}">
  <meta property="article:section" content="${escapeHtml(pageMeta.categoryLabel)}">` : ""}
  <meta name="twitter:card" content="summary_large_image">
  <meta name="twitter:title" content="${escapeHtml(fullTitle)}">
  <meta name="twitter:description" content="${escapeHtml(subtitle)}">
  <meta name="twitter:image" content="${escapeHtml(ogImageUrl)}">
  <meta name="twitter:image:alt" content="cowsh: Real Linux on your Mac">
  ${jsonLdTag}
  <script>
    (function () {
      try {
        var t = localStorage.getItem("cowsh-wiki-theme");
        var meta = document.querySelector('meta[name="color-scheme"]');
        if (t === "dark" || t === "light") {
          if (meta) meta.setAttribute("content", t);
          document.documentElement.setAttribute("data-theme", t);
        }
      } catch (_) {}
    })();
  </script>
  <link rel="stylesheet" href="${rootPrefix}assets/${escapeHtml(styleAsset)}">
${ANALYTICS_HEAD_HTML}
</head>
<body class="${isHome ? "page-home" : "page-doc"}">
  <a class="skip-link" href="#main-content">Skip to main content</a>

  <header class="site-header">
    <div class="header-inner">
      <div class="header-left">
        <button type="button" id="open-nav-btn" class="icon-btn mobile-only" aria-label="Open navigation menu" aria-haspopup="dialog" aria-controls="nav-dialog" aria-expanded="false">
          <svg width="20" height="20" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" aria-hidden="true"><path d="M4 6h16M4 12h16M4 18h16"/></svg>
        </button>
        <a class="brand" href="${pageUrl("index", rootPrefix)}">
          <img class="brand-mark" src="${rootPrefix}assets/logo-128.png" alt="" width="30" height="30" decoding="async">
          <span class="brand-name">cowsh</span>
        </a>
        <span class="version-badge">v${escapeHtml(SITE.version)}</span>
        <nav class="top-nav" aria-label="Top navigation">${topNavLinks}</nav>
      </div>

      <div class="header-actions">
        <button type="button" id="open-search-btn" class="search-trigger" aria-haspopup="dialog" aria-controls="search-dialog" aria-label="Search documentation">
          <svg width="15" height="15" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" aria-hidden="true"><circle cx="11" cy="11" r="7"/><path d="M21 21l-4.3-4.3"/></svg>
          <span>Search docs</span>
          <kbd class="search-kbd" aria-hidden="true">/</kbd>
        </button>

        <button type="button" id="theme-toggle-btn" class="icon-btn" aria-label="Toggle color theme" title="Cycle theme: Auto / Dark / Light">
          <span class="theme-label" id="theme-label">Auto</span>
        </button>

        <a class="header-link" href="${escapeHtml(SITE.repoUrl)}" target="_blank" rel="noopener noreferrer">GitHub</a>
      </div>
    </div>
  </header>

  <div class="wiki-shell">
    <aside class="sidebar-rail" aria-label="Documentation navigation">
      <nav aria-label="Primary documentation navigation">
        ${renderSidebarNav(pageMeta.slug, rootPrefix, "side")}
      </nav>
    </aside>

    <main id="main-content" class="main-col" tabindex="-1">
      <article class="wiki-article">
        ${articleHeaderHtml}

        ${inlineTocHtml}

        <div class="article-body">
          ${htmlBody}
        </div>

        ${relatedHtml}

        ${pagerHtml}

        <div class="article-meta-foot">
          <a href="${escapeHtml(sourceDocUrl)}" target="_blank" rel="noopener noreferrer">Edit this page on GitHub</a>
        </div>
      </article>
    </main>

    <aside class="toc-rail" aria-label="On this page">
      ${
        tocHtml
          ? `<div class="toc-sticky">
              <p class="toc-heading">On this page</p>
              <nav class="toc-nav" aria-label="Page sections">
                ${tocHtml}
              </nav>
            </div>`
          : ""
      }
    </aside>
  </div>

  <footer class="site-footer">
    <div class="footer-inner">
      ${renderFooterSitemap(rootPrefix)}
      <div class="footer-bottom">
        <p><strong>cowsh</strong> <code>v${escapeHtml(SITE.version)}</code> · ${escapeHtml(SITE.snapshotFormat)} · ${escapeHtml(SITE.poolProtocol)} · Linux <code>${escapeHtml(SITE.kernelVersion)}</code></p>
        <p>Built by <a href="${escapeHtml(SITE.authorUrl)}">${escapeHtml(SITE.author)}</a> · <a href="${escapeHtml(SITE.repoUrl)}/blob/main/LICENSE" target="_blank" rel="noopener noreferrer">${escapeHtml(SITE.license)}</a> · <a href="${escapeHtml(SITE.repoUrl)}" target="_blank" rel="noopener noreferrer">GitHub</a></p>
      </div>
    </div>
  </footer>

  <dialog id="nav-dialog" class="wiki-dialog nav-drawer" aria-labelledby="nav-drawer-title" closedby="any">
    <div class="dialog-head">
      <h2 id="nav-drawer-title">Navigation</h2>
      <form method="dialog">
        <button type="submit" class="icon-btn" aria-label="Close navigation menu">Close</button>
      </form>
    </div>
    <nav class="drawer-nav" aria-label="Mobile documentation navigation">
      ${renderSidebarNav(pageMeta.slug, rootPrefix, "drawer")}
    </nav>
    <div class="drawer-footer">
      <span class="version-badge">v${escapeHtml(SITE.version)}</span>
      <a href="${escapeHtml(SITE.repoUrl)}" target="_blank" rel="noopener noreferrer">GitHub</a>
    </div>
  </dialog>

  <dialog id="search-dialog" class="wiki-dialog search-dialog" aria-labelledby="search-dialog-title" closedby="any">
    <div class="dialog-head">
      <h2 id="search-dialog-title">Search cowsh Docs</h2>
      <form method="dialog">
        <button type="submit" class="icon-btn" aria-label="Close search dialog">Esc</button>
      </form>
    </div>
    <search>
      <label for="wiki-search-input" class="visually-hidden">Search pages, commands, flags, and architecture</label>
      <input id="wiki-search-input" type="search" placeholder="Search commands, flags, Cowfile, matrix, MCP, CWPL..." autocomplete="off" spellcheck="false">
    </search>
    <p id="search-status" class="search-status" aria-live="polite">Type to search across all pages and sections.</p>
    <ul id="search-results" class="search-results"></ul>
  </dialog>

  <script src="${rootPrefix}assets/${escapeHtml(scriptAsset)}" defer></script>
</body>
</html>
`;
}

function renderRedirectHtml(targetRel, origin) {
  const absoluteTarget = `${origin}/${targetRel}`;
  return `<!DOCTYPE html>
<html lang="en">
<head>
  <meta charset="utf-8">
  <meta name="robots" content="noindex, follow">
  <title>Redirecting | ${escapeHtml(SITE.name)}</title>
  <link rel="canonical" href="${escapeHtml(absoluteTarget)}">
  <meta http-equiv="refresh" content="0; url=../${escapeHtml(targetRel)}">
  <script>location.replace("../${targetRel.replaceAll('"', '\\"')}");</script>
</head>
<body>
  <p>Moved to <a href="../${escapeHtml(targetRel)}">${escapeHtml(absoluteTarget)}</a>.</p>
</body>
</html>
`;
}

function renderNotFoundHtml(styleAsset) {
  return `<!DOCTYPE html>
<html lang="en" data-root="./">
<head>
  <meta charset="utf-8">
  <meta name="viewport" content="width=device-width, initial-scale=1">
  <meta name="color-scheme" content="dark light">
  <meta name="robots" content="noindex, nofollow">
  <title>Page Not Found | ${escapeHtml(SITE.name)}</title>
  <link rel="icon" href="./favicon.ico" sizes="any">
  <link rel="icon" type="image/png" sizes="32x32" href="./assets/favicon-32x32.png">
  <link rel="stylesheet" href="./assets/${escapeHtml(styleAsset)}">
${ANALYTICS_HEAD_HTML}
</head>
<body>
  <main id="main-content" class="not-found">
    <h1>Page not found</h1>
    <p>That documentation page does not exist at this path.</p>
    <p><a class="btn-primary" href="./">Return to cowsh Docs</a></p>
  </main>
</body>
</html>
`;
}

function copyAssets() {
  const outAssets = path.join(DIST_DIR, "assets");
  fs.mkdirSync(outAssets, { recursive: true });
  let styleAsset = "";
  let scriptAsset = "";
  for (const name of fs.readdirSync(ASSETS_DIR)) {
    const srcPath = path.join(ASSETS_DIR, name);
    if (name === "style.css") {
      const buf = fs.readFileSync(srcPath);
      styleAsset = `style.${shortHash(buf)}.css`;
      fs.writeFileSync(path.join(outAssets, styleAsset), buf);
    } else if (name === "wiki.js") {
      const buf = fs.readFileSync(srcPath);
      scriptAsset = `wiki.${shortHash(buf)}.js`;
      fs.writeFileSync(path.join(outAssets, scriptAsset), buf);
    } else {
      fs.copyFileSync(srcPath, path.join(outAssets, name));
    }
  }
  if (!styleAsset || !scriptAsset) {
    throw new Error("Missing style.css or wiki.js in wiki/assets");
  }
  const publicDir = path.join(__dirname, "public");
  if (fs.existsSync(publicDir)) {
    for (const name of fs.readdirSync(publicDir)) {
      fs.copyFileSync(path.join(publicDir, name), path.join(DIST_DIR, name));
    }
  }
  return { styleAsset, scriptAsset };
}

function renderServiceWorkerJs(buildId) {
  return `const BUILD_ID = "${buildId}";
const CACHE_NAME = "cowsh-wiki-" + BUILD_ID;
const IMMUTABLE_RE = /\\/(?:assets\\/(?:style|wiki)|search-index)\\.[0-9a-f]{10}\\.(?:css|js|json)$/;

self.addEventListener("install", function (event) {
  event.waitUntil(self.skipWaiting());
});

self.addEventListener("activate", function (event) {
  event.waitUntil(
    caches.keys().then(function (keys) {
      return Promise.all(
        keys
          .filter(function (k) {
            return k.indexOf("cowsh-wiki-") === 0 && k !== CACHE_NAME;
          })
          .map(function (k) {
            return caches.delete(k);
          })
      );
    }).then(function () {
      return self.clients.claim();
    })
  );
});

self.addEventListener("fetch", function (event) {
  var req = event.request;
  if (req.method !== "GET") return;
  var url = new URL(req.url);
  if (url.origin !== self.location.origin) return;
  if (url.pathname.endsWith("/version.json") || url.pathname.endsWith("/sw.js")) return;

  if (IMMUTABLE_RE.test(url.pathname)) {
    event.respondWith(
      caches.match(req).then(function (cached) {
        if (cached) return cached;
        return fetch(req).then(function (resp) {
          if (resp.ok) {
            var copy = resp.clone();
            caches.open(CACHE_NAME).then(function (c) {
              c.put(req, copy);
            });
          }
          return resp;
        });
      })
    );
    return;
  }

  var accept = req.headers.get("accept") || "";
  if (req.mode === "navigate" || accept.indexOf("text/html") !== -1) {
    event.respondWith(
      fetch(req.url, { cache: "no-cache", credentials: "same-origin", redirect: "follow" })
        .then(function (resp) {
          if (resp.redirected) {
            return Response.redirect(resp.url, 302);
          }
          if (resp.ok) {
            var copy = resp.clone();
            caches.open(CACHE_NAME).then(function (c) {
              c.put(req, copy);
            });
          }
          return resp;
        })
        .catch(function () {
          return caches.match(req);
        })
    );
  }
});
`;
}

function verifyDist(emittedHtmlFiles) {
  const idsByFile = new Map();
  const linksToVerify = [];

  for (const filePath of emittedHtmlFiles) {
    const html = fs.readFileSync(filePath, "utf8");
    const rel = path.relative(DIST_DIR, filePath);

    if (!html.includes('<html lang="en"')) {
      throw new Error(`${rel}: missing lang="en" on <html>`);
    }
    const h1Matches = html.match(/<h1\b/g) || [];
    if (h1Matches.length !== 1) {
      throw new Error(`${rel}: expected exactly 1 <h1>, found ${h1Matches.length}`);
    }
    const headingLevels = [...html.matchAll(/<h([1-6])\b/g)].map((m) => Number(m[1]));
    for (let i = 1; i < headingLevels.length; i++) {
      if (headingLevels[i] - headingLevels[i - 1] > 1) {
        throw new Error(
          `${rel}: skipped heading level h${headingLevels[i - 1]} -> h${headingLevels[i]}`
        );
      }
    }

    const ids = new Set();
    for (const m of html.matchAll(/\sid="([^"]+)"/g)) {
      ids.add(m[1]);
    }
    idsByFile.set(path.resolve(filePath), ids);

    for (const m of html.matchAll(/\s(?:href|src)="([^"]+)"/g)) {
      const target = m[1];
      if (/^(https?:|mailto:|tel:|data:)/i.test(target)) continue;
      linksToVerify.push({ fromFile: filePath, target });
    }
  }

  for (const { fromFile, target } of linksToVerify) {
    const hashIdx = target.indexOf("#");
    const rawPath = hashIdx === -1 ? target : target.slice(0, hashIdx);
    const fragment = hashIdx === -1 ? "" : target.slice(hashIdx + 1);
    const resolved = rawPath
      ? path.resolve(path.dirname(fromFile), rawPath)
      : path.resolve(fromFile);
    let finalFile = resolved;
    if (fs.existsSync(finalFile) && fs.statSync(finalFile).isDirectory()) {
      finalFile = path.join(finalFile, "index.html");
    }
    if (!fs.existsSync(finalFile)) {
      throw new Error(
        `Broken internal reference in ${path.relative(DIST_DIR, fromFile)}: ${target} -> missing ${finalFile}`
      );
    }
      if (fragment) {
        const targetIds = idsByFile.get(finalFile);
        if (targetIds && !targetIds.has(fragment)) {
          throw new Error(
            `Broken anchor in ${path.relative(DIST_DIR, fromFile)}: ${target} (#${fragment} not found in ${path.relative(DIST_DIR, finalFile)})`
          );
        }
      }
  }

  for (const requiredFile of [
    "CNAME",
    "robots.txt",
    "sitemap.xml",
    "llms.txt",
    "llms-full.txt",
    "version.json",
    "sw.js",
    "assets/og-image.png",
    "assets/apple-touch-icon.png",
    "assets/site.webmanifest",
  ]) {
    if (!fs.existsSync(path.join(DIST_DIR, requiredFile))) {
      throw new Error(`Missing required SEO/hosting artifact: ${requiredFile}`);
    }
  }

  const origin = SITE.defaultOrigin.replace(/\/$/, "");
  for (const filePath of emittedHtmlFiles) {
    const rel = path.relative(DIST_DIR, filePath);
    if (rel === "404.html") continue;
    const html = fs.readFileSync(filePath, "utf8");
    if (!html.includes(`<link rel="canonical" href="${origin}/`)) {
      throw new Error(`${rel}: canonical link missing expected origin ${origin}`);
    }
    if (!html.includes(`property="og:image" content="${origin}/assets/og-image.png"`)) {
      throw new Error(`${rel}: missing og:image with origin ${origin}`);
    }
    const ldMatch = html.match(/<script type="application\/ld\+json">([\s\S]*?)<\/script>/);
    if (!ldMatch) {
      throw new Error(`${rel}: missing JSON-LD structured data`);
    }
    JSON.parse(ldMatch[1]);
  }
}

function writeSeoFiles(sitemapEntries, compiledPages) {
  const origin = SITE.defaultOrigin.replace(/\/$/, "");
  const urlNodes = sitemapEntries
    .map(
      ({ loc, lastmod, priority }) => `  <url>
    <loc>${escapeHtml(loc)}</loc>
    <lastmod>${lastmod}</lastmod>
    <changefreq>weekly</changefreq>
    <priority>${priority}</priority>
  </url>`
    )
    .join("\n");
  const sitemapXml = `<?xml version="1.0" encoding="UTF-8"?>
<urlset xmlns="http://www.sitemaps.org/schemas/sitemap/0.9">
${urlNodes}
</urlset>
`;
  fs.writeFileSync(path.join(DIST_DIR, "sitemap.xml"), sitemapXml);

  const robotsTxt = `User-agent: *
Allow: /

Sitemap: ${origin}/sitemap.xml
# LLM index: ${origin}/llms.txt
# Full LLM docs: ${origin}/llms-full.txt
`;
  fs.writeFileSync(path.join(DIST_DIR, "robots.txt"), robotsTxt);

  const llmsSections = CATEGORIES.map((cat) => {
    const lines = cat.pages.map((p) => {
      const url = `${origin}/${p.slug === "index" ? "" : `${p.slug}/`}`;
      return `- [${p.title}](${url}): ${p.summary}`;
    });
    return `## ${cat.label}\n\n${lines.join("\n")}`;
  }).join("\n\n");

  const llmsTxt = `# ${SITE.shortName} (v${SITE.version})

> ${SITE.tagline}. Built on Apple Silicon Hypervisor.framework with Linux ${SITE.kernelVersion}, ${SITE.snapshotFormat} snapshots, APFS CoW ext4 disks, ${SITE.poolProtocol} worker pool, Cowfile builds, parallel matrix testing, cowsh-sdk Rust crate, and native MCP.

- Documentation: ${origin}/
- Full Markdown Docs: ${origin}/llms-full.txt
- Source Repository: ${SITE.repoUrl}
- License: ${SITE.license}

${llmsSections}
`;
  fs.writeFileSync(path.join(DIST_DIR, "llms.txt"), llmsTxt);

  const llmsFullBody = compiledPages
    .map(({ pageMeta, compiled }) => {
      const mdPath = path.join(CONTENT_DIR, `${pageMeta.slug}.md`);
      const raw = fs.readFileSync(mdPath, "utf8");
      const { body } = parseFrontmatter(raw);
      const cleanBody = body
        .replace(/\{\{[a-z0-9:-]+\}\}\s*/g, "")
        .trim();
      const url = `${origin}/${pageMeta.slug === "index" ? "" : `${pageMeta.slug}/`}`;
      return `# ${compiled.title}\n\nURL: ${url}\nSummary: ${compiled.subtitle}\n\n${cleanBody}`;
    })
    .join("\n\n================================================================================\n\n");
  fs.writeFileSync(path.join(DIST_DIR, "llms-full.txt"), `${llmsFullBody}\n`);
}

function build() {
  fs.rmSync(DIST_DIR, { recursive: true, force: true });
  fs.mkdirSync(DIST_DIR, { recursive: true });
  fs.writeFileSync(path.join(DIST_DIR, ".nojekyll"), "");
  const { styleAsset, scriptAsset } = copyAssets();

  const origin = SITE.defaultOrigin.replace(/\/$/, "");
  const searchIndex = [];
  const compiledPages = [];

  for (let i = 0; i < ALL_PAGES.length; i++) {
    const pageMeta = ALL_PAGES[i];
    const isHome = pageMeta.slug === "index";
    const rootPrefix = isHome ? "./" : "../";
    const mdStat = fs.statSync(path.join(CONTENT_DIR, `${pageMeta.slug}.md`));
    const lastmod = mdStat.mtime.toISOString().slice(0, 10);
    const compiled = compileMarkdownPage(pageMeta, rootPrefix);
    compiledPages.push({ pageMeta, isHome, rootPrefix, lastmod, compiled });
    searchIndex.push(...compiled.searchEntries);
  }

  const searchJson = JSON.stringify(searchIndex, null, 2);
  const searchIndexAsset = `search-index.${shortHash(searchJson)}.json`;
  fs.writeFileSync(path.join(DIST_DIR, searchIndexAsset), searchJson);

  const buildHashInput = JSON.stringify({
    site: SITE,
    categories: CATEGORIES,
    styleAsset,
    scriptAsset,
    searchIndexAsset,
    pages: compiledPages.map((p) => ({
      slug: p.pageMeta.slug,
      title: p.compiled.title,
      subtitle: p.compiled.subtitle,
      meta: p.compiled.meta,
      body: p.compiled.htmlBody,
    })),
  });
  const buildId = shortHash(buildHashInput);

  fs.writeFileSync(
    path.join(DIST_DIR, "version.json"),
    JSON.stringify({ build: buildId, version: SITE.version }, null, 2) + "\n"
  );
  fs.writeFileSync(path.join(DIST_DIR, "sw.js"), renderServiceWorkerJs(buildId));

  const emittedHtmlFiles = [];
  const sitemapEntries = [];

  for (let i = 0; i < compiledPages.length; i++) {
    const { pageMeta, isHome, rootPrefix, lastmod, compiled } = compiledPages[i];
    const prevPage = i > 0 ? ALL_PAGES[i - 1] : null;
    const nextPage = i + 1 < ALL_PAGES.length ? ALL_PAGES[i + 1] : null;

    const html = renderPageHtml({
      pageMeta,
      compiled,
      prevPage,
      nextPage,
      rootPrefix,
      lastmod,
      styleAsset,
      scriptAsset,
      searchIndexAsset,
      buildId,
    });

    const outDir = isHome ? DIST_DIR : path.join(DIST_DIR, pageMeta.slug);
    fs.mkdirSync(outDir, { recursive: true });
    const outFile = path.join(outDir, "index.html");
    fs.writeFileSync(outFile, html);
    emittedHtmlFiles.push(outFile);
    sitemapEntries.push({
      loc: `${origin}/${isHome ? "" : `${pageMeta.slug}/`}`,
      lastmod,
      priority: isHome
        ? "1.0"
        : pageMeta.categoryId === "start"
          ? "0.9"
          : pageMeta.categoryId === "guides"
            ? "0.85"
            : "0.9",
    });
  }

  const redirectFiles = [];
  for (const r of LEGACY_REDIRECTS) {
    const rDir = path.join(DIST_DIR, r.from);
    fs.mkdirSync(rDir, { recursive: true });
    const rFile = path.join(rDir, "index.html");
    fs.writeFileSync(rFile, renderRedirectHtml(r.to, origin));
    redirectFiles.push(rFile);
  }

  writeSeoFiles(sitemapEntries, compiledPages);

  const notFoundPath = path.join(DIST_DIR, "404.html");
  fs.writeFileSync(notFoundPath, renderNotFoundHtml(styleAsset));
  emittedHtmlFiles.push(notFoundPath);

  verifyDist(emittedHtmlFiles);
  console.log(
    `Built ${ALL_PAGES.length} docs pages + ${redirectFiles.length} redirects + llms.txt/llms-full.txt (build=${buildId}, v${SITE.version}, ${searchIndex.length} search entries) into ${DIST_DIR}`
  );
}

build();
