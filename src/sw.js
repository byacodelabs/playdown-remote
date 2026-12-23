// Keeps a copy of the page on the phone, so the app opens and says what is
// wrong when the computer cannot be reached, instead of a browser error page.
// The computer always comes first: the copy is used only when it does not
// answer, or not within 3 seconds.
//
// Plain ES2017, like the page: Safari 12 has to run this.

// The name carries the companion's version: a new version drops the old copy.
const CACHE = "playdown-remote-__VERSION__";
// Only the page and what it loads. Everything else (/ws, /auth, /api/...) is
// left to the browser and never kept.
const SHELL = ["/", "/assets/xterm.css", "/assets/xterm.js", "/assets/addon-fit.js", "/assets/addon-webgl.js"];

self.addEventListener("install", (e) => {
  e.waitUntil(caches.open(CACHE).then((c) => c.addAll(SHELL)).then(() => self.skipWaiting()));
});

self.addEventListener("activate", (e) => {
  e.waitUntil(
    caches.keys()
      .then((keys) => Promise.all(keys.filter((k) => k !== CACHE).map((k) => caches.delete(k))))
      .then(() => self.clients.claim())
  );
});

self.addEventListener("fetch", (e) => {
  const url = new URL(e.request.url);
  if (e.request.method !== "GET" || url.origin !== self.location.origin || SHELL.indexOf(url.pathname) < 0) return;
  // "?fresh" is the page replacing a copy that is out of date. It has to get
  // the computer's answer and never the copy: stay out.
  if (url.search.indexOf("fresh") >= 0) return;
  const key = url.pathname;
  let copy = null;
  const fresh = fetch(e.request).then((res) => {
    // The proxy in front answers 502 while the companion is down: not the page.
    if (!res.ok) throw new Error("status " + res.status);
    copy = res.clone();
    return res;
  });
  const kept = () => caches.open(CACHE).then((c) => c.match(key));
  const slow = new Promise((_, no) => setTimeout(no, 3000));
  e.respondWith(Promise.race([fresh, slow]).catch(() => kept().then((hit) => hit || fresh)));
  // Keep what the computer sent for next time, also when it came too late.
  e.waitUntil(fresh.then(() => caches.open(CACHE)).then((c) => c.put(key, copy)).catch(() => {}));
});
