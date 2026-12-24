// Keeps the page as the server shows it now: a message on /web/events says that something
// was written, and the page fetches itself again and changes only what differs.
const FIRST_RETRY = 5000;
const LAST_RETRY = 60000;
let retry = FIRST_RETRY;
let running = false;
let again = false;

const say = (text, on) => {
  const live = document.querySelector("[data-live]");
  live.classList.toggle("on", on);
  // The same words again would be read out again.
  if (live.textContent !== text) live.textContent = text;
};

// Makes `old` like `fresh`. What scripts or the reader changed stays: whether a button
// shows, whether details are open, and the line on live updates.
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
  const [was, now] = [[...old.childNodes], [...fresh.childNodes]];
  if (was.length === now.length && was.every((n, i) => n.nodeName === now[i].nodeName)) {
    was.forEach((n, i) => sync(n, now[i]));
  } else {
    old.replaceChildren(...now);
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
      const answer = await fetch(location.href, { headers, redirect: "error" });
      if (!answer.ok) throw new Error(answer.status);
      const fresh = new DOMParser().parseFromString(await answer.text(), "text/html");
      sync(document.querySelector("main"), fresh.querySelector("main"));
      document.title = fresh.title;
      document.dispatchEvent(new Event("refreshed"));
      say("即時更新中", true);
    } catch {
      say("沒有更新到，請重新整理這一頁", false);
    }
  } while (again);
  running = false;
};

const listen = () => {
  const events = new EventSource("/web/events");
  // A write may have come before the stream opened, or while it was closed.
  events.onopen = () => {
    retry = FIRST_RETRY;
    refresh();
  };
  events.onmessage = refresh;
  events.onerror = () => {
    say("即時更新中斷，正在重新連線", false);
    // The browser tries again by itself, unless the server refused.
    if (events.readyState !== EventSource.CLOSED) return;
    setTimeout(listen, retry);
    retry = Math.min(retry * 2, LAST_RETRY);
  };
};

listen();
