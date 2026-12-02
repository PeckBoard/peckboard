// The one script of the PeckBoard sites (API.md, "Live Updates", "Browser
// Keys" and "Live Hooks"). Every page works without it. It never turns a
// string into HTML: it sets text, classes, attributes and `hidden` on
// elements the server rendered, creates hidden form fields, reloads or
// navigates.
(function () {
  "use strict";

  var DB_NAME = "peckboard-live";
  var STORE = "keys";
  var KEY_ID = "browser";
  var RELOAD_GAP_MS = 10000;

  var skew = 0; // seconds to add to the page clock to get the hub's
  var pending = {}; // action id -> form, until a final result
  var baseline = null; // the dashboard this page was shown with
  var stale = false; // a reload is wanted
  var actionStates = null; // Activity results already rendered or seen
  var answeredAt = 0; // when an action last got its final answer
  var RESULT_HOLD_MS = 2000;

  function all(selector, root) {
    return Array.prototype.slice.call(
      (root || document).querySelectorAll(selector),
    );
  }

  function now() {
    return Math.floor(Date.now() / 1000);
  }

  // ── the browser key ───────────────────────────────────────────────────

  function b64url(buffer) {
    var bytes = new Uint8Array(buffer);
    var text = "";
    for (var i = 0; i < bytes.length; i++)
      text += String.fromCharCode(bytes[i]);
    return btoa(text)
      .replace(/\+/g, "-")
      .replace(/\//g, "_")
      .replace(/=+$/, "");
  }

  function request(req) {
    return new Promise(function (resolve, reject) {
      req.onsuccess = function () {
        resolve(req.result);
      };
      req.onerror = function () {
        reject(req.error);
      };
    });
  }

  function database() {
    var open = indexedDB.open(DB_NAME, 1);
    open.onupgradeneeded = function () {
      open.result.createObjectStore(STORE);
    };
    return request(open);
  }

  function storedKey() {
    return database().then(function (db) {
      return request(
        db.transaction(STORE, "readonly").objectStore(STORE).get(KEY_ID),
      );
    });
  }

  function save(record) {
    return database().then(function (db) {
      return request(
        db
          .transaction(STORE, "readwrite")
          .objectStore(STORE)
          .put(record, KEY_ID),
      );
    });
  }

  // Ed25519 where the browser has it, else ECDSA P-256 (WebKit).
  function generate() {
    function make(alg, params) {
      return crypto.subtle
        .generateKey(params, false, ["sign", "verify"])
        .then(function (pair) {
          return crypto.subtle
            .exportKey("raw", pair.publicKey)
            .then(function (raw) {
              return {
                alg: alg,
                publicKey: b64url(raw),
                privateKey: pair.privateKey,
              };
            });
        });
    }
    return make("ed25519", { name: "Ed25519" }).catch(function () {
      return make("es256", { name: "ECDSA", namedCurve: "P-256" });
    });
  }

  // This site's key, made once. The private half is not extractable.
  function browserKey() {
    return storedKey().then(function (found) {
      if (found) return found;
      return generate().then(function (record) {
        return save(record).then(function () {
          return record;
        });
      });
    });
  }

  function sign(record, text) {
    var params =
      record.alg === "ed25519"
        ? { name: "Ed25519" }
        : { name: "ECDSA", hash: "SHA-256" };
    return crypto.subtle
      .sign(params, record.privateKey, new TextEncoder().encode(text))
      .then(b64url);
  }

  function canSign() {
    return Boolean(window.indexedDB && window.crypto && crypto.subtle);
  }

  // ── sign-in: send the public key with the form ────────────────────────

  function hidden(form, name, value) {
    var input = form.querySelector('input[type="hidden"][name="' + name + '"]');
    if (!input) {
      input = document.createElement("input");
      input.type = "hidden";
      input.name = name;
      form.appendChild(input);
    }
    input.value = value;
  }

  function wireLogin() {
    all('form[action="/web/login"]').forEach(function (form) {
      form.addEventListener("submit", function (event) {
        if (!canSign()) return;
        event.preventDefault();
        browserKey()
          .then(function (key) {
            hidden(form, "browser_key_alg", key.alg);
            hidden(form, "browser_key", key.publicKey);
          })
          // Without a key the sign-in still works; only actions are missing.
          .catch(function () {})
          .then(function () {
            form.submit();
          });
      });
    });
  }

  // ── reloading ─────────────────────────────────────────────────────────

  // Someone is in the middle of something a reload would throw away.
  function occupied() {
    var focused = document.activeElement;
    var editing = all("details[open] form").some(function (form) {
      var state = form.getAttribute("data-live-state");
      return !state || state === "error";
    });
    return (
      Object.keys(pending).length > 0 ||
      editing ||
      Boolean(focused && /^(INPUT|TEXTAREA|SELECT)$/.test(focused.tagName))
    );
  }

  var retry = null;

  // The page's content changed: let the server render it again.
  function refresh() {
    stale = true;
    if (occupied()) {
      clearTimeout(retry);
      retry = setTimeout(refresh, 5000);
      return;
    }
    // An action's answer just came in: let it be read before the page goes.
    var hold = answeredAt + RESULT_HOLD_MS - Date.now();
    if (hold > 0) {
      clearTimeout(retry);
      retry = setTimeout(refresh, hold);
      return;
    }
    var last = 0;
    var key = "pb-reload:" + window.location.pathname;
    try {
      last = Number(window.sessionStorage.getItem(key)) || 0;
      var wait = RELOAD_GAP_MS - (Date.now() - last);
      if (wait > 0) {
        // Reloaded just now: try again once the gap has passed, so a
        // change that arrived meanwhile is not lost.
        clearTimeout(retry);
        retry = setTimeout(refresh, wait);
        return;
      }
      window.sessionStorage.setItem(key, String(Date.now()));
    } catch (error) {
      return;
    }
    window.location.reload();
  }

  // ── applying events ───────────────────────────────────────────────────

  function setText(root, text) {
    all("[data-live-text]", root).forEach(function (el) {
      el.textContent = text;
    });
  }

  var INSTALL_WORDS = {
    installed: "Installed on your PeckBoard.",
    declined: "Declined in your PeckBoard. Nothing was installed.",
    cancelled: "Cancelled. Nothing was installed.",
    expired: "The request expired. Nothing was installed.",
  };

  function applyInstall(id, state) {
    all('[data-live-topic="install_request"]').forEach(function (el) {
      if (el.getAttribute("data-live-request") !== id) return;
      var shown = el.getAttribute("data-live-state");
      if (shown) {
        if (shown !== state) refresh();
      } else if (INSTALL_WORDS[state]) {
        el.classList.remove("pend");
        el.classList.toggle("ok", state === "installed");
        setText(el, INSTALL_WORDS[state]);
      }
    });
  }

  var JOIN_WORDS = {
    approved: "An owner accepted your request.",
    rejected: "An owner declined your request.",
  };

  function applyJoin(teamId, requestId, state) {
    if (state === "pending") return;
    all("[data-live-join]").forEach(function (el) {
      if (el.getAttribute("data-live-join") === requestId) el.hidden = true;
    });
    // A prior answer for this team may be replayed after a new request.
    var changed = false;
    all('[data-live-topic="join_request"][data-live-team]').forEach(
      function (el) {
        if (
          el.getAttribute("data-live-team") !== teamId ||
          el.getAttribute("data-live-request") !== requestId
        )
          return;
        if (JOIN_WORDS[state]) {
          el.classList.remove("state-pending");
          setText(el, JOIN_WORDS[state]);
          changed = true;
        }
      },
    );
    // The rest of the page (the form, the member note) follows the answer.
    if (changed) refresh();
  }

  function applyPresence(server) {
    var online = server.online;
    all("[data-live-server]").forEach(function (el) {
      el.setAttribute("data-live-online", online ? "true" : "false");
      all(".dot, .trust", el).forEach(function (mark) {
        mark.classList.toggle("on", online);
      });
      setText(el, online ? "Connected" : "Not connected");
    });
  }

  function applyDashboard(server, snapshot) {
    applyPresence(server);
    var section = document.querySelector('[data-live-topic="dashboard"]');
    if (!snapshot || !section) return;
    // What the page shows is built from the snapshot; the time it was made
    // and the confirmations counter do not change it.
    var shape = JSON.stringify([
      snapshot.server_label,
      snapshot.version,
      snapshot.items,
      snapshot.assistants,
      snapshot.teams,
    ]);
    if (baseline === null) {
      baseline = shape;
      // Rendered before any snapshot had arrived, or from an older one than
      // the socket brought first (a newer one came between page and socket).
      var rendered = section.getAttribute("data-live-snapshot") || "";
      if (
        document.querySelector("[data-live-hide-when-snapshot]") ||
        (rendered && rendered !== snapshot.generated_at)
      )
        refresh();
    } else if (shape !== baseline) {
      refresh();
    }
  }

  function serverName(config) {
    var card = document.querySelector(".srvcard b");
    var name = card ? card.textContent.trim() : "";
    return (
      name ||
      (config && config.getAttribute("data-live-server-name")) ||
      "your PeckBoard"
    );
  }

  function say(form, state, text) {
    form.setAttribute("data-live-state", state);
    all("[data-live-action-status]", form).forEach(function (el) {
      el.textContent = text;
    });
  }

  function busy(form, on) {
    all('button, input[type="submit"]', form).forEach(function (el) {
      el.disabled = on;
    });
  }

  function statusWords(result) {
    var name = serverName(document.querySelector("[data-live-config]"));
    var words = {
      sent: "Sending…",
      waiting_confirm: "Confirm on " + name,
      done: "Done",
      declined: "Declined on " + name,
      refused: "Refused",
      failed: "Failed",
    }[result.status];
    if (!words) return result.status;
    return result.message ? words + ": " + result.message : words;
  }

  function applyResult(result) {
    var form = pending[result.id];
    if (!form) return;
    // A poll answered late must not undo what the socket already said.
    if (
      result.status === "sent" &&
      form.getAttribute("data-live-state") !== "sent"
    )
      return;
    say(form, result.status, statusWords(result));
    if (result.status === "waiting_confirm" || result.status === "sent") return;
    delete pending[result.id];
    busy(form, false);
    // The field the answer was for must not hold back the refresh.
    if (form.contains(document.activeElement)) document.activeElement.blur();
    answeredAt = Date.now();
    if (stale) refresh();
  }

  function handle(event) {
    switch (event.topic) {
      case "login":
        // The page load claims the session (a socket cannot set a cookie).
        if (
          event.state !== "pending" &&
          document.querySelector('[data-live-topic="login"]')
        ) {
          window.location.assign("/web/login");
        }
        break;
      case "install_request":
        applyInstall(event.id, event.state);
        break;
      case "join_request":
        applyJoin(event.team_id, event.request_id, event.state);
        break;
      case "dashboard":
        applyDashboard(event.server, event.snapshot);
        break;
      case "action":
        applyResult(event.result);
        // The socket and poll both replay past results.
        var activity = document.querySelector("[data-live-action-states]");
        if (!activity) break;
        if (actionStates === null)
          actionStates = JSON.parse(activity.getAttribute("data-live-action-states"));
        if (actionStates[event.result.id] !== event.result.status) {
          actionStates[event.result.id] = event.result.status;
          refresh();
        }
        break;
    }
  }

  // ── the socket, and polling when it will not stay open ────────────────

  var failures = 0;
  var delay = 1000;
  var polling = false;

  function onLoginPage() {
    return Boolean(document.querySelector('[data-live-topic="login"]'));
  }

  function check(id) {
    fetch("/web/actions/" + encodeURIComponent(id), {
      credentials: "same-origin",
    })
      .then(function (response) {
        return response.ok ? response.json() : null;
      })
      .then(function (result) {
        if (result) applyResult(result);
      })
      .catch(function () {});
  }

  function poll() {
    polling = true;
    fetch("/web/live/state", { credentials: "same-origin" })
      .then(function (response) {
        if (response.status === 403) {
          window.location.reload();
          return null;
        }
        return response.ok ? response.json() : null;
      })
      .then(function (body) {
        if (!body) return;
        skew = body.server_time - now();
        body.events.forEach(handle);
        Object.keys(pending).forEach(check);
      })
      .catch(function () {})
      .then(function () {
        setTimeout(poll, onLoginPage() ? 3000 : 10000);
      });
  }

  function connect() {
    if (polling) return;
    var socket;
    try {
      var scheme = window.location.protocol === "https:" ? "wss:" : "ws:";
      socket = new WebSocket(
        scheme + "//" + window.location.host + "/web/live",
      );
    } catch (error) {
      poll();
      return;
    }
    socket.onmessage = function (message) {
      var frame;
      try {
        frame = JSON.parse(message.data);
      } catch (error) {
        return;
      }
      if (frame.type === "hello") {
        skew = frame.server_time - now();
        failures = 0;
        delay = 1000;
      } else if (frame.type === "event") {
        handle(frame.event);
      }
    };
    socket.onclose = function (event) {
      if (event.code === 4401) {
        window.location.reload();
        return;
      }
      if (event.code === 4000) {
        setTimeout(connect, 500);
        return;
      }
      failures += 1;
      if (event.code === 4429 || failures >= 3) {
        poll();
        return;
      }
      setTimeout(connect, delay);
      delay = Math.min(delay * 2, 60000);
    };
  }

  // ── actions ───────────────────────────────────────────────────────────

  function hex(bytes) {
    var out = "";
    for (var i = 0; i < bytes.length; i++)
      out += (256 + bytes[i]).toString(16).slice(1);
    return out;
  }

  // The action's parameters: the form's fields, typed as the contract says.
  function paramsOf(form) {
    var params = {};
    Array.prototype.forEach.call(form.elements, function (el) {
      var name = el.name;
      if (!name || name === "csrf" || name === "kind") return;
      if (el.type === "radio" && !el.checked) return;
      if (name === "enabled" || name === "listed") {
        params[name] =
          el.type === "checkbox" ? el.checked : el.value === "true";
      } else if (name === "expires_in_hours") {
        params[name] = Number(el.value);
      } else {
        params[name] = el.value;
      }
    });
    return params;
  }

  function send(form, config) {
    var field = form.elements.namedItem("csrf");
    var kind = form.getAttribute("data-live-action");
    var params = paramsOf(form);
    busy(form, true);
    say(form, "sent", "Sending…");
    storedKey()
      .then(function (key) {
        if (!key) throw new Error("Sign in on this site to act here.");
        var payload = JSON.stringify({
          v: 1,
          server: config.getAttribute("data-live-server-id"),
          host: config.getAttribute("data-live-host"),
          ts: now() + skew,
          nonce: hex(crypto.getRandomValues(new Uint8Array(16))),
          action: { kind: kind, params: params },
        });
        return sign(key, payload).then(function (signature) {
          return fetch("/web/actions", {
            method: "POST",
            credentials: "same-origin",
            headers: { "Content-Type": "application/json" },
            body: JSON.stringify({
              csrf: field ? field.value : "",
              signed: { payload: payload, signature: signature },
            }),
          });
        });
      })
      .then(function (response) {
        return response.json().then(function (body) {
          if (response.status !== 202)
            throw new Error(body.error || "That did not work.");
          pending[body.id] = form;
          // The result may have arrived before the answer did.
          check(body.id);
        });
      })
      .catch(function (error) {
        busy(form, false);
        say(form, "error", error.message || "That did not work.");
      });
  }

  function wireActions() {
    var config = document.querySelector("[data-live-config]");
    all("form[data-live-action]").forEach(function (form) {
      form.addEventListener("submit", function (event) {
        // Without these the plain post answers with an explanation.
        if (!config || !canSign()) return;
        event.preventDefault();
        send(form, config);
      });
    });
  }

  wireLogin();
  wireActions();
  // Only a page with something to update opens a socket.
  if (
    document.querySelector(
      "[data-live-server], [data-live-topic], form[data-live-action]",
    )
  ) {
    if (window.WebSocket) connect();
    else poll();
  }
})();
