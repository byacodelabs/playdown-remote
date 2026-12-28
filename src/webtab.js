// Runs in every page the Web tab shows, in a world of its own: the page can
// neither see it nor call it. It tells the phone where the text fields are and
// when one takes the focus, and hands lists over: a list opens as a window of
// the computer, which is not part of the picture.
(() => {
  if (globalThis.playdownPick) return;
  const tell = (m) => playdownTell(JSON.stringify(m));
  const NO_TEXT = /^(button|checkbox|color|file|hidden|image|radio|range|reset|submit)$/;
  const takesText = (e) =>
    !!e && (e.isContentEditable ||
      ((e.tagName === "TEXTAREA" || (e.tagName === "INPUT" && !NO_TEXT.test(e.type))) && !e.readOnly && !e.disabled));
  const focused = () => {
    let e = document.activeElement;
    while (e && e.shadowRoot && e.shadowRoot.activeElement) e = e.shadowRoot.activeElement;
    return takesText(e) ? e : null;
  };

  let was = null;
  const look = () => {
    const now = focused();
    if (now === was) return;
    was = now;
    tell({ focus: !!now, password: !!now && now.type === "password" });
  };
  // After the event: moving from field to field is one change, not two.
  addEventListener("focusin", () => setTimeout(look), true);
  addEventListener("focusout", () => setTimeout(look), true);
  // The phone's keyboard opened and took half of the page.
  addEventListener("resize", () => { if (was) was.scrollIntoView({ block: "center" }); });

  // Where a finger opens the keyboard. An iPhone or iPad allows that only while
  // the finger lifts, too early to ask us what is there: it has to know before.
  const FIELDS = "input,textarea,[contenteditable]";
  const near = (field, hit) => // itself, its label, or what is drawn over it
    !!hit && (hit.contains(field) || (field.parentElement || field).contains(hit) || (hit.closest("label") || {}).control === field);
  const fields = () => {
    const found = Array.from(document.querySelectorAll(FIELDS)).filter(takesText);
    if (was && !found.includes(was) && was.isConnected) found.push(was); // inside a component
    if (!found.length) return [];
    const at = [];
    try {
      let dx = 0, dy = 0;
      for (let w = window; w !== top; w = w.parent) {
        const r = w.frameElement.getBoundingClientRect(); // of another site: not ours to know
        dx += r.left + w.frameElement.clientLeft;
        dy += r.top + w.frameElement.clientTop;
      }
      const v = top.visualViewport;
      for (const e of found) {
        const r = e.getBoundingClientRect();
        const left = Math.max(r.left, 0), right = Math.min(r.right, innerWidth);
        const up = Math.max(r.top, 0), low = Math.min(r.bottom, innerHeight);
        if (right - left < 4 || low - up < 4) continue; // out of sight
        if (!near(e, e.getRootNode().elementFromPoint((left + right) / 2, (up + low) / 2))) continue;
        const place = [left + dx - v.offsetLeft, up + dy - v.offsetTop, right - left, low - up];
        at.push(place.map((n) => Math.round(n * v.scale)).concat(e.type === "password" ? 1 : 0));
        if (at.length === 40) break;
      }
    } catch (e) { return []; }
    return at;
  };
  let said = "[]";
  setInterval(() => {
    if (document.hidden) return; // another tab is on screen
    const at = fields(), now = JSON.stringify(at);
    if (now === said) return;
    said = now;
    tell({ fields: at });
  }, 300);

  let list = null;
  addEventListener("mousedown", (ev) => {
    const s = ev.composedPath().find((n) => n.tagName === "SELECT");
    if (!s || s.disabled || s.multiple || s.size > 1) return;
    ev.preventDefault();
    s.focus();
    list = s;
    tell({ select: Array.from(s.options).slice(0, 500).map((o) => [o.label.slice(0, 200), !o.disabled]), at: s.selectedIndex });
  }, true);
  globalThis.playdownPick = (i) => {
    const s = list;
    list = null;
    if (!s || !s.options[i] || i === s.selectedIndex) return;
    s.selectedIndex = i;
    for (const kind of ["input", "change"]) s.dispatchEvent(new Event(kind, { bubbles: true }));
  };
})();
