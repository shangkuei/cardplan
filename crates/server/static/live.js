// Keeps the page as the server shows it now: a message on /web/events says that something
// was written, and the page fetches itself again and changes only what differs.
const FIRST_RETRY = 5000;
const LAST_RETRY = 60000;
const PATIENCE = 10000;
let retry = FIRST_RETRY;
let running = false;
let again = false;
let events;

const say = (text, on) => {
  const live = document.querySelector("[data-live]");
  live.classList.toggle("on", on);
  // The same words again would be read out again.
  if (live.textContent !== text) live.textContent = text;
};

// What tells an element from the ones beside it; an item of a list goes by the first thing
// in it when it has none of its own.
const KEYS = ["id", "aria-labelledby"].concat(
  ["live", "box", "plan", "lane", "column", "card", "chip", "closed", "decision", "finding"]
    .concat(["event", "item", "near"])
    .map((name) => `data-${name}`),
);
const own = (node) =>
  KEYS.filter((k) => node?.hasAttribute?.(k)).map((k) => `${k}=${node.getAttribute(k)}`);
const key = (node) => {
  let keys = own(node);
  if (!keys.length && node.nodeName === "LI") keys = own(node.firstElementChild);
  return [node.nodeName, ...keys].join(" ");
};

// Makes `old` like `fresh`, keeping the elements both have. What scripts or the reader
// changed stays: whether a button shows, whether details are open, and the line on live
// updates.
const sync = (old, fresh) => {
  if (old.nodeType !== Node.ELEMENT_NODE) {
    if (old.data !== fresh.data) old.data = fresh.data;
    return;
  }
  if (old.matches("[data-live]")) return;
  const kept = (name) => name === "hidden" || name === "open";
  for (const { name } of [...old.attributes]) {
    if (!kept(name) && !fresh.hasAttribute(name)) old.removeAttribute(name);
  }
  for (const { name, value } of fresh.attributes) {
    if (!kept(name) && old.getAttribute(name) !== value) old.setAttribute(name, value);
  }
  let next = old.firstChild;
  for (const child of [...fresh.childNodes]) {
    const wanted = key(child);
    let same = next;
    // Text only matches text in its own place, or it would skip the elements before it.
    if (child.nodeType === Node.ELEMENT_NODE) {
      while (same && key(same) !== wanted) same = same.nextSibling;
    } else if (same?.nodeName !== child.nodeName) {
      same = null;
    }
    if (!same) {
      old.insertBefore(child, next);
      continue;
    }
    while (next !== same) {
      const gone = next;
      next = next.nextSibling;
      gone.remove();
    }
    next = same.nextSibling;
    sync(same, child);
  }
  while (next) {
    const gone = next;
    next = next.nextSibling;
    gone.remove();
  }
};

const refresh = async () => {
  if (running) {
    again = true;
    return;
  }
  running = true;
  do {
    again = false;
    try {
      // The header keeps a page in the background from changing the filters kept.
      const headers = { "x-refresh": "1" };
      const signal = AbortSignal.timeout(PATIENCE);
      const answer = await fetch(location.href, { headers, signal, redirect: "error" });
      if (!answer.ok) throw new Error(answer.status);
      const fresh = new DOMParser().parseFromString(await answer.text(), "text/html");
      sync(document.querySelector("main"), fresh.querySelector("main"));
      document.title = fresh.title;
      document.dispatchEvent(new Event("refreshed"));
      // The stream may have broken off meanwhile, and said so.
      if (events.readyState === EventSource.OPEN) say("即時更新中", true);
    } catch {
      say("沒有更新到，請重新整理這一頁", false);
    }
  } while (again);
  running = false;
};

const listen = () => {
  events = new EventSource("/web/events");
  // A write may have come before the stream opened, or while it was closed.
  events.onopen = () => {
    retry = FIRST_RETRY;
    refresh();
  };
  events.onmessage = refresh;
  events.onerror = () => {
    // The browser tries again by itself, unless the server refused, as it does once the
    // login has expired.
    if (events.readyState !== EventSource.CLOSED) {
      say("即時更新中斷，正在重新連線", false);
      return;
    }
    say("即時更新中斷，請重新整理這一頁", false);
    setTimeout(listen, retry);
    retry = Math.min(retry * 2, LAST_RETRY);
  };
};

// Back on the page after a while away, it is right at once.
document.addEventListener("visibilitychange", () => {
  if (!document.hidden) refresh();
});

listen();
