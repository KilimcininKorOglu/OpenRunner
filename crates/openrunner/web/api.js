/** The calls to the server and the loops that repeat them. */

/** A call that failed; `code` names the reason and `key` the setting, if any. */
export class ApiError extends Error {
  constructor(code, key) {
    super(code);
    this.code = code;
    this.key = key;
  }
}

async function call(path, options) {
  let response;
  let body;
  try {
    response = await fetch(path, { credentials: "same-origin", ...options });
    body = await response.json();
  } catch (error) {
    if (error.name === "AbortError") {
      throw error;
    }
    throw new ApiError("offline");
  }
  if (!response.ok) {
    throw new ApiError(body.error ?? "internal", body.key);
  }
  return body;
}

export function get(path, signal) {
  return call(path, { signal });
}

function send(method, path, body) {
  return call(path, {
    method,
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify(body),
  });
}

export function post(path, body) {
  return send("POST", path, body);
}

export function put(path, body) {
  return send("PUT", path, body);
}

/** Tells the page about a failed call, or with null that calls work again. */
export function report(error) {
  const code = error === null ? null : (error.code ?? "internal");
  window.dispatchEvent(new CustomEvent("problem", { detail: code }));
}

function sleep(wait, signal) {
  return new Promise((resolve) => {
    const timer = setTimeout(resolve, wait);
    signal.addEventListener(
      "abort",
      () => {
        clearTimeout(timer);
        resolve();
      },
      { once: true },
    );
  });
}

/** Resolves when the reader looks at the page. */
function seen(signal) {
  if (!document.hidden) {
    return Promise.resolve();
  }
  return new Promise((resolve) => {
    document.addEventListener("visibilitychange", resolve, { once: true, signal });
    signal.addEventListener("abort", resolve, { once: true });
  });
}

/**
 * Runs `work` until it returns false or `signal` ends it, with `wait`
 * milliseconds between two runs and none while the page is hidden. A failure
 * is reported and the work is tried again.
 */
export async function repeat(signal, wait, work) {
  while (!signal.aborted) {
    try {
      const again = await work();
      report(null);
      if (again === false) {
        return;
      }
    } catch (error) {
      if (signal.aborted) {
        return;
      }
      report(error);
    }
    await sleep(wait, signal);
    await seen(signal);
  }
}
