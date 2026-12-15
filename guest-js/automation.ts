export type SelectorState = "attached" | "detached" | "visible" | "hidden";

// Serialized into the page; these functions must not capture host variables.
export function selectorMatches(selector: string, state: SelectorState) {
  const node = document.querySelector(selector);
  if (state === "attached") return !!node;
  if (state === "detached") return !node;
  if (!node) return state === "hidden";
  const rect = node.getBoundingClientRect();
  const visible = rect.width > 0 && rect.height > 0 &&
    !["hidden", "collapse"].includes(getComputedStyle(node).visibility);
  return state === "visible" ? visible : !visible;
}

async function poll(test: () => unknown, cancel: string, timeout: number) {
  let stopped = false;
  const stop = () => {
    stopped = true;
    clearTimeout(timer);
    window.removeEventListener(cancel, stop);
  };
  const timer = setTimeout(stop, timeout);
  window.addEventListener(cancel, stop);
  try {
    while (!stopped) {
      if (await test()) return true;
      await new Promise((resolve) => setTimeout(resolve, 100));
    }
    return false;
  } finally {
    stop();
  }
}

export function waitSource(fn: Function, cancel: string, timeout: number) {
  return '(...args) => (' + poll.toString() + ')(() => (' +
    Function.prototype.toString.call(fn) + ')(...args),' +
    JSON.stringify("wf-poll-" + cancel) + ',' + JSON.stringify(timeout) + ')';
}
