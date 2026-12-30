// The gate for page sends (runtime ADR-149 D2). `serve_page` puts this
// ahead of a page's own content, so it runs before any of the page's
// scripts, in the same realm as them.
//
// It tells the app, over a port only it holds, the text of the marked
// element (`data-peko-send`) under the pointer or holding focus, and
// when a real click lands on one. The app decides what is sent (D3).
//
// It also gives a page that saves data (runtime ADR-166) `peko.app`: the
// page hears what its app holds and asks for changes, each of which needs
// a real click, key press or choice just before it.
//
// Two things must hold against the page's scripts: they never get the
// port, and only a trusted click reports a send. So everything the gate
// calls while it holds the port is a reference taken here, before the
// page can replace it, and is called through `apply`, never as a method.
(function () {
  "use strict";
  var apply = Reflect.apply;
  var getter = function (proto, name) {
    return Object.getOwnPropertyDescriptor(proto, name).get;
  };
  var listen = EventTarget.prototype.addEventListener;
  var halt = Event.prototype.stopImmediatePropagation;
  var sourceOf = getter(MessageEvent.prototype, "source");
  var dataOf = getter(MessageEvent.prototype, "data");
  var portsOf = getter(MessageEvent.prototype, "ports");
  var targetOf = getter(Event.prototype, "target");
  var post = MessagePort.prototype.postMessage;
  var closest = Element.prototype.closest;
  var attribute = Element.prototype.getAttribute;
  var setAttribute = Element.prototype.setAttribute;
  var query = Document.prototype.querySelector;
  var contains = Node.prototype.contains;
  var trim = String.prototype.trim;
  var Observer = MutationObserver;
  var observe = MutationObserver.prototype.observe;
  var begin = MessagePort.prototype.start;
  var now = Date.now;
  var Promised = Promise;
  var doc = document;
  var host = window.parent;

  var MARK = "data-peko-send";
  var SELECTOR = "[" + MARK + "]";
  var MAX = 500;
  var APP = "#peko-app";
  // How long after a click, key press or choice a page may save, once.
  var TOUCH_MS = 2000;

  var port = null;
  var pointed = null;
  var focused = null;
  var told = null;
  var marked = false;
  var touched = -Infinity;
  var asked = 0;
  var waiting = Object.create(null);
  var hearers = Object.create(null);
  var hearing = 0;
  var view = null;

  function say(message) {
    if (port) apply(post, port, [message]);
  }

  /** The marked element `node` is or is in. */
  function markedAt(node) {
    try {
      return node && node.nodeType === 1 ? apply(closest, node, [SELECTOR]) : null;
    } catch (_) {
      return null;
    }
  }

  /** What a click on `element` sends, or null when it holds nothing sendable. */
  function textOf(element) {
    var value = apply(attribute, element, [MARK]);
    if (typeof value !== "string") return null;
    value = apply(trim, value, []);
    return value.length >= 1 && value.length <= MAX ? value : null;
  }

  function report() {
    if (!marked && apply(query, doc, [SELECTOR])) {
      marked = true;
      say({ kind: "marked" });
    }
    var element = pointed || focused;
    if (element && !apply(contains, doc, [element])) element = null;
    var text = element ? textOf(element) : null;
    if (text !== told) {
      told = text;
      say({ kind: "show", text: text });
    }
  }

  function hear(fn) {
    try {
      apply(fn, undefined, [view]);
    } catch (_) {}
  }

  /** What the app says over `from`: what the page's app holds, or how a change went. */
  function heard(event) {
    if (!event.isTrusted || apply(targetOf, event, []) !== port) return;
    var data = apply(dataOf, event, []);
    if (data.kind === "app") {
      view = data.view;
      try {
        apply(setAttribute, doc.documentElement, ["data-peko-app", ""]);
      } catch (_) {}
      for (var i = 0; i < hearing; i++) hear(hearers[i]);
    } else if (data.kind === "done" && waiting[data.n]) {
      var settle = waiting[data.n];
      delete waiting[data.n];
      settle(data.error);
    }
  }

  /** Ask the app for one change, for the touch just made. */
  function act(action) {
    return new Promised(function (resolve, reject) {
      if (!port || now() - touched > TOUCH_MS) {
        reject("Saving here needs a click first, in a group in Peko Chat.");
        return;
      }
      touched = -Infinity;
      var n = ++asked;
      // First, so that a value that cannot be sent leaves nothing waiting.
      say({ kind: "act", n: n, action: action });
      waiting[n] = function (error) {
        if (error) reject(error);
        else resolve();
      };
    });
  }

  window.peko = {
    app: {
      on: function (fn) {
        hearers[hearing++] = fn;
        if (view) hear(fn);
      },
      add: function (list, value) {
        return act({ do: "add", list: list, value: value });
      },
      change: function (list, id, value) {
        return act({ do: "change", list: list, id: id, value: value });
      },
      remove: function (list, id) {
        return act({ do: "remove", list: list, id: id });
      },
    },
  };

  function touch(event) {
    if (event.isTrusted) touched = now();
  }

  function on(target, type, handler) {
    apply(listen, target, [type, handler, true]);
  }

  // The app hands the port over once the page has loaded, and a new one
  // if the reader gains a way to reply later. A trusted event cannot be
  // made by a script, and stopping it here keeps it from every listener
  // the page adds.
  on(window, "message", function (event) {
    if (!event.isTrusted) return;
    if (apply(sourceOf, event, []) !== host) return;
    // The second gives a page its app where its reader can't reply.
    var said = apply(dataOf, event, []);
    if (said !== "peko-page-port" && said !== "peko-page-app-port") return;
    var ports = apply(portsOf, event, []);
    if (!ports || !ports[0]) return;
    apply(halt, event, []);
    port = ports[0];
    on(port, "message", heard);
    apply(begin, port, []);
    try {
      // So a page can show its buttons only where they send.
      if (said === "peko-page-port") apply(setAttribute, doc.documentElement, ["data-peko", ""]);
    } catch (_) {}
    if (apply(query, doc, [APP])) say({ kind: "app" });
    if (marked) say({ kind: "marked" });
    told = null;
    report();
  });

  on(doc, "pointerover", function (event) {
    pointed = markedAt(event.target);
    report();
  });
  on(doc, "pointerout", function (event) {
    // Leaving the page, not moving within it.
    if (!event.relatedTarget) {
      pointed = null;
      report();
    }
  });
  on(doc, "focusin", function (event) {
    focused = markedAt(event.target);
    report();
  });
  on(doc, "focusout", function () {
    focused = null;
    report();
  });

  on(doc, "click", touch);
  on(doc, "change", touch);
  on(doc, "keydown", function (event) {
    if (event.key === "Enter") touch(event);
  });

  // A click a person made (a key press that activates a button is one
  // too). On a touch screen nothing pointed at the element first, so the
  // click also shows its text: the app drops this send and takes the next.
  on(doc, "click", function (event) {
    if (!event.isTrusted) return;
    var element = markedAt(event.target);
    if (!element) return;
    var text = textOf(element);
    if (text === null) return;
    pointed = element;
    report();
    say({ kind: "send", text: text });
  });

  // A form keeps its button's text up to date; a page adds and removes
  // elements.
  apply(observe, new Observer(report), [
    doc,
    { subtree: true, childList: true, attributes: true, attributeFilter: [MARK] },
  ]);
})();
