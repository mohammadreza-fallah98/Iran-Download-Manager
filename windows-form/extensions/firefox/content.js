const API = typeof browser !== "undefined" ? browser : chrome;
const BADGE_COLOR = "#ff6611";

let config = null; // { auto_extensions, excluded_sites, block_key, intercept, ... } from the app

function getExt(url) {
  try {
    const path = new URL(url).pathname;
    const dot = path.lastIndexOf(".");
    if (dot >= 0) return path.slice(dot + 1).toLowerCase();
  } catch (_) {}
  return "";
}

function extMatches(pattern, ext) {
  return pattern.endsWith("*") ? ext.startsWith(pattern.slice(0, -1)) : pattern === ext;
}

function siteExcluded(url) {
  let host = "";
  try { host = new URL(url).hostname.toLowerCase(); } catch (_) { return false; }
  return config.excluded_sites.split(/\s+/).filter(Boolean).some(p => {
    p = p.toLowerCase();
    return p.startsWith("*.") ? host === p.slice(2) || host.endsWith(p.slice(1)) : host === p;
  });
}

// File types that are worth a download badge even when they are not in the app's list
const EXTRA_EXT = new Set([
  "xpi", "crx", "msi", "msix", "msu", "cab", "deb", "rpm", "dmg", "pkg", "apk", "aab", "ipa", "iso", "img", "bin",
  "torrent", "jar", "whl", "tar", "tgz", "xz", "zst", "lz", "7z", "rar", "zip", "gz", "bz2", "exe",
  "epub", "mobi", "csv", "xls", "xlsx", "xlsm", "ppt", "pptx", "odt", "ods", "odp", "rtf", "pdf", "doc", "docx",
  "mkv", "mp4", "webm", "mov", "avi", "flv", "m4v", "wmv", "mp3", "flac", "ogg", "wav", "aac", "m4a"
]);

function isDownloadLink(url, anchor) {
  if (!config || !config.intercept) return false;
  if (!url || (!url.startsWith("http://") && !url.startsWith("https://"))) return false;
  if (siteExcluded(url)) return false;
  // A link that asks for a download, or points to a file of a known type
  if (anchor && anchor.hasAttribute("download")) return true;
  const ext = getExt(url);
  if (!ext) return false;
  return EXTRA_EXT.has(ext) || config.auto_extensions.split(/\s+/).filter(Boolean).some(p => extMatches(p.toLowerCase(), ext));
}

// True while the user holds the key that lets the browser handle the download itself
function blockKeyHeld(e) {
  switch (config && config.block_key) {
    case "Alt": return e.altKey;
    case "Ctrl": return e.ctrlKey;
    case "Shift": return e.shiftKey;
    default: return false;
  }
}

function sendDownload(anchor) {
  API.runtime.sendMessage({ type: "ADD_DOWNLOAD", url: anchor.href, referrer: location.href, fileName: "" });
}

// Badges live in one layer outside the page's layout and are drawn on top of their links,
// so the site's elements never move.
const REPOSITION_MS = 500; // catches layout changes that fire no event (animations, lazy content)
const badges = new Map(); // anchor -> badge button
const injected = new WeakSet();
const intercepted = new WeakSet();
let layerHost = null;
let layerRoot = null;
let framePending = false;

function createLayer() {
  // Shadow DOM keeps the site's CSS from overriding the badges
  layerHost = document.createElement("div");
  layerHost.style.cssText = "all:initial !important; position:fixed !important; top:0 !important; left:0 !important; width:0 !important; height:0 !important; z-index:2147483647 !important;";
  layerRoot = layerHost.attachShadow({ mode: "closed" });
  const style = document.createElement("style");
  style.textContent = `
      button {
        all: unset; box-sizing: border-box; position: fixed; white-space: nowrap; direction: ltr;
        padding: 1px 6px; background: ${BADGE_COLOR}; color: #fff; border-radius: 3px;
        font: 11px/16px sans-serif; cursor: pointer; user-select: none;
        box-shadow: 0 1px 4px rgba(0,0,0,.4);
      }
      button:hover { filter: brightness(1.2); }
      button:focus-visible { outline: 2px solid #fff; outline-offset: 1px; }
  `;
  layerRoot.append(style);
  window.addEventListener("scroll", schedulePosition, { capture: true, passive: true });
  window.addEventListener("resize", schedulePosition, { passive: true });
  setInterval(schedulePosition, REPOSITION_MS);
}

function createBadge(anchor) {
  // Built with DOM calls only
  const button = document.createElement("button");
  button.type = "button";
  button.title = "Download with Iran Download Manager";
  button.textContent = "⬇ IDM";
  button.addEventListener("click", e => {
    e.preventDefault();
    e.stopPropagation();
    sendDownload(anchor);
  });
  return button;
}

// The visible box of the link; some links have an empty box and only their children are drawn
function linkRect(anchor) {
  for (const el of [anchor, ...anchor.children]) {
    const rect = el.getClientRects()[0];
    if (rect && rect.width > 0 && rect.height > 0) return rect;
  }
  return null;
}

// Null when the link is hidden, off screen, or covered (sticky header, dialog, ...)
function visibleRect(anchor) {
  if (anchor.checkVisibility && !anchor.checkVisibility({ checkOpacity: true, checkVisibilityCSS: true })) return null;
  const rect = linkRect(anchor);
  if (!rect || rect.bottom <= 0 || rect.right <= 0 || rect.top >= window.innerHeight || rect.left >= window.innerWidth) return null;
  const x = Math.min(Math.max(rect.left + rect.width / 2, 0), window.innerWidth - 1);
  const y = Math.min(Math.max(rect.top + rect.height / 2, 0), window.innerHeight - 1);
  const top = anchor.getRootNode().elementFromPoint(x, y);
  return !top || top === layerHost || anchor.contains(top) ? rect : null;
}

function positionBadges() {
  framePending = false;
  if (!layerHost.isConnected) document.documentElement.append(layerHost);
  for (const [anchor, badge] of badges) {
    if (!anchor.isConnected) {
      badge.remove();
      badges.delete(anchor);
      injected.delete(anchor);
      continue;
    }
    const rect = visibleRect(anchor);
    badge.style.display = rect ? "block" : "none";
    if (!rect) continue;
    // Top-right corner, inside the link
    badge.style.left = `${Math.max(0, rect.right - badge.offsetWidth)}px`;
    badge.style.top = `${rect.top}px`;
  }
}

function schedulePosition() {
  if (framePending) return;
  framePending = true;
  requestAnimationFrame(positionBadges);
}

function injectButton(anchor) {
  if (injected.has(anchor)) return;
  injected.add(anchor);

  if (!layerHost) createLayer();
  const badge = createBadge(anchor);
  badges.set(anchor, badge);
  layerRoot.append(badge);
  schedulePosition();

  // A link that was removed and added again keeps its earlier click listener
  if (intercepted.has(anchor)) return;
  intercepted.add(anchor);

  // Intercept direct click on the link itself
  anchor.addEventListener("click", e => {
    if (blockKeyHeld(e)) {
      API.runtime.sendMessage({ type: "BYPASS" });
      return; // let the browser download it
    }
    e.preventDefault();
    e.stopPropagation();
    sendDownload(anchor);
  }, true);
}

function scanLinks() {
  document.querySelectorAll("a[href]").forEach(a => {
    if (isDownloadLink(a.href, a)) injectButton(a);
  });
}

API.runtime.sendMessage({ type: "GET_CONFIG" }).then(cfg => {
  config = cfg;
  scanLinks();
  const observer = new MutationObserver(scanLinks);
  observer.observe(document.body, { childList: true, subtree: true });
}).catch(() => {});
