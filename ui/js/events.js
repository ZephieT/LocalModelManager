"use strict";
// The manager's event stream (GET /lmm/events): pushes model, job and settings changes
// so the page refreshes when something happens instead of polling every few seconds.
// Part of the built-in UI: index.html loads these files in order and they share one global scope.

// connected: the stream is open. lastId: the newest event id, sent back on reconnect so
// the manager replays what was missed (or sends "resync" when it can't).
const eventStream = { connected: false, lastId: "", handlers: new Set(), started: false };

// fn(event) runs for every event. Returns a function that removes it.
function onEvent(fn) {
  eventStream.handlers.add(fn);
  return () => eventStream.handlers.delete(fn);
}

function notifyHandlers(event) {
  for (const fn of [...eventStream.handlers]) {
    try { fn(event); } catch (e) { console.error(e); }
  }
}

// Reads a text/event-stream body and calls handle(id, data) for each message.
async function readEventStream(body, handle) {
  const reader = body.getReader();
  const decoder = new TextDecoder();
  let pending = "";
  let id = "";
  let data = [];
  for (;;) {
    const { done, value } = await reader.read();
    pending += decoder.decode(value, { stream: !done });
    const lines = pending.split(/\r\n|\r|\n/);
    pending = done ? "" : lines.pop();
    for (const line of lines) {
      if (line === "") {
        if (data.length) handle(id, data.join("\n"));
        data = [];
        continue;
      }
      if (line.startsWith(":")) continue;
      const colon = line.indexOf(":");
      const field = colon < 0 ? line : line.slice(0, colon);
      const value = colon < 0 ? "" : line.slice(colon + 1).replace(/^ /, "");
      if (field === "data") data.push(value);
      else if (field === "id") id = value;
    }
    if (done) return;
  }
}

function setStreamConnected(on) {
  if (eventStream.connected === on) return;
  eventStream.connected = on;
  notifyHandlers({ code: on ? "stream_open" : "stream_closed" });
}

// Keeps one stream open, reconnecting with a growing delay (1 s up to 10 s).
async function connectEvents() {
  if (eventStream.started) return;
  eventStream.started = true;
  let delay = 1000;
  for (;;) {
    try {
      const headers = { Accept: "text/event-stream" };
      if (eventStream.lastId) headers["Last-Event-ID"] = eventStream.lastId;
      const r = await fetch("/lmm/events", { headers });
      if (!r.ok || !r.body) throw new Error("HTTP " + r.status);
      await readEventStream(r.body, (id, data) => {
        let event;
        try { event = JSON.parse(data); } catch { return; }
        if (id) eventStream.lastId = id;
        if (event.code === "connected") {
          delay = 1000;
          setStreamConnected(true);
          return;
        }
        notifyHandlers(event);
      });
    } catch { /* The status poll tells the user when the manager is unreachable. */ }
    setStreamConnected(false);
    await new Promise((r) => setTimeout(r, delay));
    delay = Math.min(delay * 2, 10000);
  }
}

// Resolves with the next event fn accepts, or null after ms.
function nextEvent(fn, ms) {
  return new Promise((resolve) => {
    let off = () => {};
    const timer = setTimeout(() => { off(); resolve(null); }, ms);
    off = onEvent((e) => {
      if (!fn(e)) return;
      clearTimeout(timer);
      off();
      resolve(e);
    });
  });
}
