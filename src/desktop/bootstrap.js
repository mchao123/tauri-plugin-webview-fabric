function installFabric(key, allowed) {
  if (!/^https?:$/.test(location.protocol)) return;
  if (window !== top) return;

  const raw = chrome.webview.postMessage.bind(chrome.webview);
  const stringify = JSON.stringify;
  const post = (value) => raw(stringify(value));
  const id = Array.from(crypto.getRandomValues(new Uint32Array(4))).join("-");
  const queue = [];
  let ready = false;
  const emit = (type, data = {}) => {
    const packet = { key, id, type, ...data };
    if (ready) post(packet);
    else queue.push(packet);
  };
  // The first document can start before with_webview installs its receiver.
  const hello = () => post({ key, id, type: "commit" });
  const retry = setInterval(hello, 100);
  const handlers = new Map();
  const checked = (value) => {
    const seen = new Set();
    const visit = (v) => {
      if (
        v === null ||
        typeof v === "boolean" ||
        typeof v === "string" ||
        Number.isFinite(v)
      )
        return;
      if (typeof v !== "object" || seen.has(v))
        throw Error("SERIALIZATION_FAILED");
      seen.add(v);
      if (Array.isArray(v)) {
        for (const item of v) visit(item);
      } else {
        if (
          Object.getPrototypeOf(v) !== Object.prototype &&
          Object.getPrototypeOf(v) !== null
        )
          throw Error("SERIALIZATION_FAILED");
        Object.values(v).forEach(visit);
      }
      seen.delete(v);
    };
    visit(value);
    return JSON.parse(JSON.stringify(value));
  };
  Object.defineProperty(window, "__wfControl", {
    value: Object.freeze({
      id,
      ack() {
        clearInterval(retry);
        ready = true;
        for (const packet of queue.splice(0)) post(packet);
      },
      error(index, message, phase) {
        emit("error", { index, message, phase });
      },
      async run(token, fn) {
        let result;
        try {
          result = await fn();
        } catch (e) {
          emit("result", { token, error: "SCRIPT_ERROR", message: String(e) });
          return;
        }
        try {
          emit("result", { token, result: checked(result) });
        } catch {
          emit("result", { token, error: "SERIALIZATION_FAILED" });
        }
      },
      send(name, payload) {
        for (const fn of handlers.get(name) ?? []) {
          try {
            fn(payload);
          } catch (e) {
            emit("error", { message: String(e) });
          }
        }
        return null;
      },
    }),
  });
  if (allowed.includes(window.origin)) {
    Object.defineProperty(window, "__FABRIC__", {
      value: Object.freeze({
        on(name, fn) {
          if (!handlers.has(name)) handlers.set(name, new Set());
          const record = (payload) => fn(payload);
          handlers.get(name).add(record);
          return () => handlers.get(name).delete(record);
        },
        emit(name, payload) {
          emit("message", { name, payload: checked(payload) });
        },
      }),
    });
  }
  hello();
  document.addEventListener("DOMContentLoaded", () => emit("dom"), {
    once: true,
  });
  window.addEventListener("load", () => emit("load"), { once: true });
}
