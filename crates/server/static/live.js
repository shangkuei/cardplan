// Keeps the page as the server shows it now: a message on /web/events says that something
// was written, and the page fetches itself again and changes only what differs.
const FIRST_RETRY = 5000;
const LAST_RETRY = 60000;
const PATIENCE = 10000;
// The server is heard from every 30 seconds; after this long, the connection is dead.
const SILENCE = 75000;
let running = false;
let again = false;
let events;
let silence;

// Runs `then` after a while, and after a longer one each time until `done`.
const backoff = (then) => {
  let wait = FIRST_RETRY;
  let timer;
  return {
    later() {
      clearTimeout(timer);
      timer = setTimeout(then, wait);
      wait = Math.min(wait * 2, LAST_RETRY);
    },
    done() {
      clearTimeout(timer);
      wait = FIRST_RETRY;
    },
  };
};

const say = (text, on) => {
  const live = document.querySelector("[data-live]");
  live.classList.toggle("on", on);
  // The same words again would be read out again.
  if (live.textContent !== text) live.textContent = text;
};

// What tells an element from the ones beside it. An item of a list goes by the first thing
// in it when it has none of its own, a label by its field, and a fact by its name.
const KEYS = ["id", "aria-labelledby", "role"].concat(
  ["box", "plan", "lane", "column", "milestone", "card", "chip", "below", "closed"]
    .concat(["decision", "finding", "event", "item", "near"])
    .map((name) => `data-${name}`),
);
const own = (node) =>
  KEYS.filter((k) => node?.hasAttribute(k)).map((k) => `${k}=${node.getAttribute(k)}`);
const key = (node) => {
  let keys = own(node);
  if (node.nodeName === "OPTION") keys = [node.value];
  if (node.nodeName === "DT") keys = [node.textContent];
  if (node.nodeName === "DD") keys = [node.previousElementSibling?.textContent];
  if (node.nodeName === "LABEL") keys = [node.querySelector("[name]")?.name];
  if (!keys.length && node.nodeName === "LI") keys = own(node.firstElementChild);
  return [node.nodeName, ...keys].join(" ");
};

// The most of `nodes` that already stand in this order among their siblings.
const inOrder = (nodes) => {
  const place = new Map([...(nodes[0]?.parentNode.children ?? [])].map((n, i) => [n, i]));
  const runs = [];
  let longest;
  for (const node of nodes) {
    const run = { node, at: place.get(node), size: 1 };
    for (const r of runs) {
      if (r.at < run.at && r.size >= run.size) {
        run.size = r.size + 1;
        run.before = r;
      }
    }
    runs.push(run);
    if (run.size > (longest?.size ?? 0)) longest = run;
  }
  const kept = new Set();
  for (let r = longest; r; r = r.before) kept.add(r.node);
  return kept;
};

// Makes `old` like `fresh`, keeping the elements both have, and in their place where that
// can be, since one that moves loses focus. What scripts or the reader changed stays:
// whether a button shows, whether details are open, and what scripts tell the reader.
const sync = (old, fresh) => {
  if (old.nodeType !== Node.ELEMENT_NODE) {
    if (old.data !== fresh.data) old.data = fresh.data;
    return;
  }
  if (old.matches("[role=status]")) return;
  const kept = (name) => name === "hidden" || name === "open";
  for (const { name } of [...old.attributes]) {
    if (!kept(name) && !fresh.hasAttribute(name)) old.removeAttribute(name);
  }
  for (const { name, value } of fresh.attributes) {
    if (!kept(name) && old.getAttribute(name) !== value) old.setAttribute(name, value);
  }
  const olds = new Map();
  for (const child of old.children) {
    const name = key(child);
    olds.set(name, [...(olds.get(name) ?? []), child]);
  }
  const pairs = new Map([...fresh.children].map((c) => [c, olds.get(key(c))?.shift()]));
  const staying = inOrder([...pairs.values()].filter(Boolean));
  for (const child of [...old.children]) if (!staying.has(child)) child.remove();
  let next = old.firstChild;
  const drop = () => {
    const gone = next;
    next = next.nextSibling;
    gone.remove();
  };
  for (const child of [...fresh.childNodes]) {
    let same = pairs.get(child);
    if (staying.has(same)) {
      while (next !== same) drop();
      next = next.nextSibling;
    } else if (same) {
      old.insertBefore(same, next);
    } else if (child.nodeType !== Node.ELEMENT_NODE && next?.nodeName === child.nodeName) {
      same = next;
      next = next.nextSibling;
    } else {
      old.insertBefore(child, next);
      continue;
    }
    sync(same, child);
  }
  while (next) drop();
};

const refresh = async () => {
  if (running) {
    again = true;
    return;
  }
  running = true;
  do {
    again = false;
    const stop = new AbortController();
    const slow = setTimeout(() => stop.abort(), PATIENCE);
    try {
      // The header keeps a page in the background from changing the filters kept.
      const headers = { "x-refresh": "1" };
      const options = { headers, signal: stop.signal, redirect: "error" };
      const answer = await fetch(location.href, options);
      if (!answer.ok) throw new Error(answer.status);
      const fresh = new DOMParser().parseFromString(await answer.text(), "text/html");
      const focused = document.activeElement;
      sync(document.querySelector("main"), fresh.querySelector("main"));
      if (focused.isConnected) focused.focus({ preventScroll: true });
      document.title = fresh.title;
      document.dispatchEvent(new Event("refreshed"));
      refreshing.done();
      // The stream may have broken off meanwhile, and said so.
      if (events.readyState === EventSource.OPEN) say("即時更新中", true);
    } catch {
      say("沒有更新到，請重新整理這一頁", false);
      refreshing.later();
    }
    clearTimeout(slow);
  } while (again);
  running = false;
};
const refreshing = backoff(refresh);

const heard = () => {
  clearTimeout(silence);
  silence = setTimeout(() => {
    say("即時更新中斷，正在重新連線", false);
    listen();
  }, SILENCE);
};

const listen = () => {
  events?.close();
  events = new EventSource("/web/events");
  heard();
  // A write may have come before the stream opened, or while it was closed.
  events.onopen = () => {
    listening.done();
    heard();
    refresh();
  };
  const news = () => {
    heard();
    refresh();
  };
  events.onmessage = news;
  // Should a write ever go untold, the next beat shows it.
  events.addEventListener("beat", news);
  events.onerror = () => {
    // The browser tries again by itself, unless the server refused, as it does once the
    // login has expired.
    if (events.readyState !== EventSource.CLOSED) {
      say("即時更新中斷，正在重新連線", false);
      return;
    }
    clearTimeout(silence);
    say("即時更新中斷，請重新整理這一頁", false);
    listening.later();
  };
};
const listening = backoff(listen);

// Back on the page after a while away, it is right at once.
document.addEventListener("visibilitychange", () => {
  if (!document.hidden) refresh();
});

listen();
