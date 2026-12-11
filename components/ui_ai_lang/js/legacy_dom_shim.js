// Copyright 2026
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

/*
 * UI-AI JavaScript surface and lightweight HTML compatibility shim.
 *
 * The browser injects __uiaiHost as a V8-backed object for the current frame.
 * It is a thin adapter over RuntimeState in src/js_bridge.rs. The scene graph
 * and SGBIN base remain immutable; element objects below are facades over
 * integer node indices, not DOM nodes.
 *
 * Required host methods:
 *   signalGet(name), queueSignal(name, value)
 *   getBox(idOrNodeIndex), resolveId(id), queryLegacyAttribute(name, value?)
 *   getNodeInfo(nodeIndex), getText(nodeIndex), getValue(nodeIndex)
 *   queueText(nodeIndex, text), queueValue(nodeIndex, value)
 *   queueProperty(nodeIndex, key, value), queueToggleClass(nodeIndex, name, force)
 *   hasClass(nodeIndex, name), scheduleCommit(), setEventBatchCallback(callback)
 *
 * Optional host methods:
 *   getProperty(nodeIndex, key), getAttribute(nodeIndex, name),
 *   reconvertFragment(parentNodeIndex, html), preventDefault(eventToken)
 */

(() => {
  "use strict";

  const HOST = globalThis.__uiaiHost;
  if (!HOST) {
    throw new Error(
      "UI-AI runtime host is unavailable. Chromium must install __uiaiHost before this script."
    );
  }

  const IS_LEGACY_PAGE = HOST.isLegacyPage === true;
  const sharedFlagsBuffer = globalThis.__uiaiSharedFlags;
  const sharedFlags = sharedFlagsBuffer instanceof ArrayBuffer
    ? new Uint32Array(sharedFlagsBuffer)
    : (ArrayBuffer.isView(sharedFlagsBuffer) ? sharedFlagsBuffer : null);

  function requestBlinkDeopt(reason) {
    if (!IS_LEGACY_PAGE) return;
    if (sharedFlags && sharedFlags.length > 2) {
      // Word 1 is diagnostic metadata; word 2 is the contractual deopt flag.
      const reasonCode = /attachShadow/.test(reason) ? 1 :
        /Document\.(write|writeln|open)/.test(reason) ? 2 : 3;
      sharedFlags[1] = reasonCode;
      sharedFlags[2] = 1;
    } else if (typeof HOST.requestDeopt === "function") {
      HOST.requestDeopt(String(reason));
    }
    if (typeof HOST.scheduleCommit === "function") {
      hostScheduleCommit();
    }
  }

  function installDeoptTraps() {
    if (!IS_LEGACY_PAGE) return;
    const wrapped = Symbol.for("uiai.deopt.trap.installed");

    const wrapMethod = (prototype, name, reason) => {
      if (!prototype || typeof prototype[name] !== "function" ||
          prototype[name][wrapped]) return;
      const original = prototype[name];
      const replacement = function(...args) {
        requestBlinkDeopt(reason);
        return Reflect.apply(original, this, args);
      };
      Object.defineProperty(replacement, wrapped, { value: true });
      Object.defineProperty(prototype, name, {
        configurable: true, writable: true, value: replacement,
      });
    };

    wrapMethod(globalThis.Element && Element.prototype,
      "attachShadow", "Element.attachShadow");
    wrapMethod(globalThis.Element && Element.prototype,
      "insertAdjacentHTML", "Element.insertAdjacentHTML");
    wrapMethod(globalThis.Document && Document.prototype,
      "write", "Document.write");
    wrapMethod(globalThis.Document && Document.prototype,
      "writeln", "Document.writeln");
    wrapMethod(globalThis.Document && Document.prototype,
      "open", "Document.open");
    wrapMethod(globalThis.Document && Document.prototype,
      "adoptNode", "Document.adoptNode");
    wrapMethod(globalThis.Document && Document.prototype,
      "importNode", "Document.importNode");
    wrapMethod(globalThis.CustomElementRegistry &&
      CustomElementRegistry.prototype, "define", "customElements.define");

    const descriptor = globalThis.Element &&
      Object.getOwnPropertyDescriptor(Element.prototype, "innerHTML");
    if (descriptor && descriptor.configurable && descriptor.set &&
        !descriptor.set[wrapped]) {
      const originalSetter = descriptor.set;
      const replacementSetter = function(value) {
        requestBlinkDeopt("Element.innerHTML");
        return Reflect.apply(originalSetter, this, [value]);
      };
      Object.defineProperty(replacementSetter, wrapped, { value: true });
      Object.defineProperty(Element.prototype, "innerHTML", {
        ...descriptor, set: replacementSetter,
      });
    }
  }

  const handlers = new Map();
  const subscriptions = new Map();
  const facades = new Map();
  const pendingResetters = new Set();
  const listenerIds = new WeakMap();
  const facadeProperties = new Map();
  let listenerSequence = 1;

  const SUPPORTED_EVENTS = new Set([
    "click", "input", "change", "submit", "pointerenter", "pointerleave", "pointermove"
  ]);

  function requireHostMethod(name) {
    if (typeof HOST[name] !== "function") {
      throw new Error("Missing UI-AI V8 host method: " + name);
    }
    return HOST[name].bind(HOST);
  }

  const hostSignalGet = requireHostMethod("signalGet");
  const hostQueueSignal = requireHostMethod("queueSignal");
  const hostGetBox = requireHostMethod("getBox");
  const hostResolveId = requireHostMethod("resolveId");
  const hostQueryAttribute = requireHostMethod("queryLegacyAttribute");
  const hostGetNodeInfo = requireHostMethod("getNodeInfo");
  const hostGetText = requireHostMethod("getText");
  const hostGetValue = requireHostMethod("getValue");
  const hostQueueText = requireHostMethod("queueText");
  const hostQueueValue = requireHostMethod("queueValue");
  const hostQueueProperty = requireHostMethod("queueProperty");
  const hostQueueToggleClass = requireHostMethod("queueToggleClass");
  const hostHasClass = requireHostMethod("hasClass");
  const hostScheduleCommit = requireHostMethod("scheduleCommit");
  const hostSetEventBatchCallback = requireHostMethod("setEventBatchCallback");

  function scheduleCommit() {
    // All host queue* calls are append-only until the renderer's pre-frame
    // hook invokes RuntimeState::commit_microtask_batch exactly once.
    hostScheduleCommit();
  }

  function eventKey(eventType, target) {
    return eventType + "\u0000" + target;
  }

  function registerHandler(target, eventType, callback) {
    if (typeof callback !== "function") {
      throw new TypeError("UI-AI event handler must be a function");
    }
    if (!SUPPORTED_EVENTS.has(eventType)) {
      throw new TypeError("Unsupported UI-AI event type: " + eventType);
    }
    const key = eventKey(eventType, String(target));
    let entry = handlers.get(key);
    if (!entry) {
      entry = new Set();
      handlers.set(key, entry);
    }
    entry.add(callback);
    return () => {
      entry.delete(callback);
      if (entry.size === 0) handlers.delete(key);
    };
  }

  function makeEvent(nativeEvent) {
    const nodeIdx = Number(nativeEvent.nodeIdx);
    const target = Number.isInteger(nodeIdx) && nodeIdx >= 0 && nodeIdx <= 0xffffffff
      ? getFacade(nodeIdx)
      : null;
    let defaultPrevented = false;
    let propagationStopped = false;

    return {
      type: nativeEvent.type,
      target,
      currentTarget: target,
      nodeIdx,
      id: nativeEvent.id == null ? null : nativeEvent.id,
      action: nativeEvent.action == null ? null : nativeEvent.action,
      name: nativeEvent.name == null ? null : nativeEvent.name,
      value: nativeEvent.value == null ? null : nativeEvent.value,
      get defaultPrevented() { return defaultPrevented; },
      preventDefault() {
        defaultPrevented = true;
        if (typeof HOST.preventDefault === "function" && nativeEvent.token != null) {
          HOST.preventDefault(nativeEvent.token);
        }
      },
      stopPropagation() { propagationStopped = true; },
      get propagationStopped() { return propagationStopped; },
    };
  }

  function dispatchNativeEvent(nativeEvent) {
    if (nativeEvent.type === "signal") {
      const bucket = subscriptions.get(nativeEvent.name);
      if (bucket) {
        const value = uiai.signals.get(nativeEvent.name);
        for (const callback of [...bucket]) callback(value);
      }
      return;
    }

    const event = makeEvent(nativeEvent);
    const targets = [];
    if (nativeEvent.action != null) targets.push(String(nativeEvent.action));
    if (nativeEvent.id != null) targets.push(String(nativeEvent.id));
    if (Number.isInteger(nativeEvent.nodeIdx) &&
        nativeEvent.nodeIdx >= 0 && nativeEvent.nodeIdx <= 0xffffffff) {
      targets.push("@node:" + nativeEvent.nodeIdx);
    }
    targets.push("*");

    const seen = new Set();
    for (const target of targets) {
      if (seen.has(target)) continue;
      seen.add(target);
      const bucket = handlers.get(eventKey(nativeEvent.type, target));
      if (!bucket) continue;
      for (const callback of [...bucket]) {
        callback(event);
        if (event.propagationStopped) return;
      }
    }
  }

  hostSetEventBatchCallback((batch) => {
    // Drop optimistic read-after-write values only after the Rust microtask
    // batch has committed. Subsequent reads now come from RuntimeState.
    for (const reset of pendingResetters) reset();
    const events = Array.isArray(batch) ? batch : [];
    for (const event of events) dispatchNativeEvent(event);
  });

  const uiai = Object.freeze({
    signals: Object.freeze({
      get(name) {
        return hostSignalGet(String(name));
      },
      set(name, value) {
        hostQueueSignal(String(name), value);
        scheduleCommit();
      },
      subscribe(name, callback) {
        if (typeof callback !== "function") throw new TypeError("subscribe callback must be a function");
        const key = String(name);
        let bucket = subscriptions.get(key);
        if (!bucket) {
          bucket = new Set();
          subscriptions.set(key, bucket);
        }
        bucket.add(callback);
        return () => {
          bucket.delete(callback);
          if (bucket.size === 0) subscriptions.delete(key);
        };
      },
    }),
    nodes: Object.freeze({
      resolve(id) {
        const nodeIdx = hostResolveId(String(id));
        return nodeIdx == null ? null : Number(nodeIdx);
      },
      setText(idOrIndex, value) {
        const nodeIdx = typeof idOrIndex === "number" ? idOrIndex : hostResolveId(String(idOrIndex));
        if (nodeIdx == null) throw new Error("Unknown UI-AI node: " + idOrIndex);
        hostQueueText(Number(nodeIdx), String(value));
        scheduleCommit();
      },
      setValue(idOrIndex, value) {
        const nodeIdx = typeof idOrIndex === "number" ? idOrIndex : hostResolveId(String(idOrIndex));
        if (nodeIdx == null) throw new Error("Unknown UI-AI node: " + idOrIndex);
        hostQueueValue(Number(nodeIdx), String(value));
        scheduleCommit();
      },
      setProperty(idOrIndex, property, value) {
        const nodeIdx = typeof idOrIndex === "number" ? idOrIndex : hostResolveId(String(idOrIndex));
        if (nodeIdx == null) throw new Error("Unknown UI-AI node: " + idOrIndex);
        hostQueueProperty(Number(nodeIdx), String(property), value);
        scheduleCommit();
      },
      toggleClass(idOrIndex, className, force) {
        const nodeIdx = typeof idOrIndex === "number" ? idOrIndex : hostResolveId(String(idOrIndex));
        if (nodeIdx == null) throw new Error("Unknown UI-AI node: " + idOrIndex);
        hostQueueToggleClass(Number(nodeIdx), String(className),
          arguments.length > 2 ? Boolean(force) : null);
        scheduleCommit();
      },
    }),
    layout: Object.freeze({
      getBox(id) {
        const box = hostGetBox(String(id));
        if (!box) return null;
        const x = Number(box.x) || 0;
        const y = Number(box.y) || 0;
        const width = Number(box.w == null ? box.width : box.w) || 0;
        const height = Number(box.h == null ? box.height : box.h) || 0;
        return Object.freeze({ x, y, w: width, h: height });
      },
    }),
    on(actionOrId, eventType, handler) {
      return registerHandler(actionOrId, eventType, handler);
    },
  });

  Object.defineProperty(globalThis, "uiai", {
    configurable: false,
    enumerable: true,
    writable: false,
    value: uiai,
  });

  function unsupported(operation, detail) {
    throw new Error(
      operation + " is not supported by the lightweight UI-AI legacy shim. " + detail
    );
  }

  function nodeInfo(nodeIdx) {
    return hostGetNodeInfo(nodeIdx) || Object.create(null);
  }

  function getNodeKey(nodeIdx, info) {
    return info.id != null && info.id !== "" ? String(info.id) : "@node:" + nodeIdx;
  }

  function parseCssLength(value) {
    const match = /^\s*(-?(?:\d+\.?\d*|\.\d+))(?:px|dp|dip)?\s*$/.exec(String(value));
    if (!match) throw new TypeError("Only finite px-like transform lengths are supported by the UI-AI shim.");
    const number = Number(match[1]);
    if (!Number.isFinite(number)) throw new TypeError("Non-finite transform component.");
    return number;
  }

  function queueTransform(nodeIdx, source) {
    const value = String(source).trim();
    if (value === "none" || value === "") {
      hostQueueProperty(nodeIdx, "translate_x", 0);
      hostQueueProperty(nodeIdx, "translate_y", 0);
      hostQueueProperty(nodeIdx, "rotate", 0);
      hostQueueProperty(nodeIdx, "scale", 1);
      return;
    }
    const expression = /([a-zA-Z]+)\(([^)]*)\)/g;
    let match;
    let consumed = "";
    let found = false;
    while ((match = expression.exec(value)) !== null) {
      found = true;
      consumed += match[0];
      const operation = match[1];
      const args = match[2].split(",").map((part) => part.trim());
      switch (operation) {
        case "translate":
          hostQueueProperty(nodeIdx, "translate_x", parseCssLength(args[0] || "0"));
          hostQueueProperty(nodeIdx, "translate_y", parseCssLength(args[1] || "0"));
          break;
        case "translateX":
          hostQueueProperty(nodeIdx, "translate_x", parseCssLength(args[0]));
          break;
        case "translateY":
          hostQueueProperty(nodeIdx, "translate_y", parseCssLength(args[0]));
          break;
        case "scale":
          hostQueueProperty(nodeIdx, "scale", Number(args[0]));
          break;
        case "rotate": {
          const angle = /^(-?(?:\d+\.?\d*|\.\d+))(deg|rad|turn)$/.exec(args[0] || "");
          if (!angle) throw new TypeError("rotate() requires deg, rad or turn.");
          let degrees = Number(angle[1]);
          if (angle[2] === "rad") degrees = degrees * 180 / Math.PI;
          if (angle[2] === "turn") degrees *= 360;
          hostQueueProperty(nodeIdx, "rotate", degrees);
          break;
        }
        default:
          throw new TypeError("Unsupported CSS transform function in UI-AI shim: " + operation);
      }
    }
    if (!found || value.replace(/\s/g, "") !== consumed.replace(/\s/g, "")) {
      throw new TypeError("Unsupported CSS transform syntax. Use translate(), translateX/Y(), scale() or rotate().");
    }
  }

  function queueStyle(nodeIdx, property, value) {
    if (property === "transform") {
      queueTransform(nodeIdx, value);
      scheduleCommit();
      return;
    }
    const map = {
      display: "display",
      opacity: "opacity",
      color: "color",
      backgroundColor: "bg",
      background: "bg",
      zIndex: "z",
      borderRadius: "radius",
      filter: "shadow",
    };
    const key = map[property] || property;
    hostQueueProperty(nodeIdx, key, value);
    scheduleCommit();
  }

  function createStyleFacade(nodeIdx) {
    const target = Object.create(null);
    return new Proxy(target, {
      get(_target, property) {
        if (typeof property !== "string") return undefined;
        if (typeof HOST.getProperty !== "function") return undefined;
        if (property === "transform") {
          const tx = HOST.getProperty(nodeIdx, "translate_x");
          const ty = HOST.getProperty(nodeIdx, "translate_y");
          const rotate = HOST.getProperty(nodeIdx, "rotate");
          const scale = HOST.getProperty(nodeIdx, "scale");
          const parts = [];
          if (tx != null || ty != null) parts.push("translate(" + Number(tx || 0) + "px, " + Number(ty || 0) + "px)");
          if (rotate != null && Number(rotate) !== 0) parts.push("rotate(" + Number(rotate) + "deg)");
          if (scale != null && Number(scale) !== 1) parts.push("scale(" + Number(scale) + ")");
          return parts.length ? parts.join(" ") : "none";
        }
        const keys = {
          background: "bg",
          backgroundColor: "bg",
          zIndex: "z",
          borderRadius: "radius",
          filter: "shadow",
        };
        return HOST.getProperty(nodeIdx, keys[property] || property);
      },
      set(_target, property, value) {
        if (typeof property !== "string") return false;
        queueStyle(nodeIdx, property, String(value));
        return true;
      },
      ownKeys() {
        return ["display", "opacity", "transform", "color", "backgroundColor", "zIndex"];
      },
      getOwnPropertyDescriptor() {
        return { enumerable: true, configurable: true };
      },
    });
  }

  function createClassList(nodeIdx) {
    const pending = new Map();
    // Optimistic values are valid only until the next Rust microtask commit.
    // After commit, reads must reflect the authoritative ClassStateMap/signal.
    pendingResetters.add(() => pending.clear());
    const has = (name) => pending.has(name) ? pending.get(name) : Boolean(hostHasClass(nodeIdx, name));
    const set = (name, enabled) => {
      pending.set(name, enabled);
      hostQueueToggleClass(nodeIdx, name, enabled);
    };
    return Object.freeze({
      add(...names) {
        for (const name of names) set(String(name), true);
        if (names.length) scheduleCommit();
      },
      remove(...names) {
        for (const name of names) set(String(name), false);
        if (names.length) scheduleCommit();
      },
      toggle(name, force) {
        const className = String(name);
        const hasForce = arguments.length > 1;
        const result = hasForce ? Boolean(force) : !has(className);
        set(className, result);
        scheduleCommit();
        return result;
      },
      contains(name) {
        return has(String(name));
      },
    });
  }

  function createRect(nodeIdx, info) {
    const box = info.id != null ? uiai.layout.getBox(info.id) : null;
    const rect = box || (typeof HOST.getBox === "function" ? HOST.getBox(nodeIdx) : null) || {};
    const x = Number(rect.x) || 0;
    const y = Number(rect.y) || 0;
    const width = Number(rect.w == null ? rect.width : rect.w) || 0;
    const height = Number(rect.h == null ? rect.height : rect.h) || 0;
    const left = x;
    const top = y;
    const right = x + width;
    const bottom = y + height;
    return Object.freeze({
      x, y, left, top, right, bottom, width, height,
      toJSON() { return { x, y, left, top, right, bottom, width, height }; },
    });
  }

  function createFacade(nodeIdx) {
    const info = nodeInfo(nodeIdx);
    const style = createStyleFacade(nodeIdx);
    const classList = createClassList(nodeIdx);
    const key = getNodeKey(nodeIdx, info);
    const listenerSet = new Map();
    let pendingText;
    let hasPendingText = false;
    let pendingValue;
    let hasPendingValue = false;
    pendingResetters.add(() => {
      hasPendingText = false;
      hasPendingValue = false;
    });

    const facade = new Proxy(Object.create(null), {
      get(_target, property) {
        switch (property) {
          case "__uiaiNodeIndex": return nodeIdx;
          case "__uiaiFacade": return true;
          case "id": return info.id == null ? "" : String(info.id);
          case "name": return info.name == null ? "" : String(info.name);
          case "tagName": return String(info.tagName || info.tag || "div").toUpperCase();
          case "nodeName": return String(info.tagName || info.tag || "div").toUpperCase();
          case "value":
            return hasPendingValue ? pendingValue : (typeof HOST.getValue === "function" ? hostGetValue(nodeIdx) : "");
          case "textContent":
            return hasPendingText ? pendingText : (hostGetText(nodeIdx) ?? "");
          case "innerHTML":
            unsupported("innerHTML", "Arbitrary markup must be parsed by Blink and reconverted through convert_html_fragment; this API cannot mutate the scene graph directly.");
            break;
          case "outerHTML":
            unsupported("outerHTML", "Arbitrary markup requires Blink fragment parsing and UI-AI reconversion.");
            break;
          case "style": return style;
          case "classList": return classList;
          case "getBoundingClientRect": return () => createRect(nodeIdx, info);
          case "getAttribute":
            return (name) => {
              const attr = String(name);
              if (attr === "id") return info.id == null ? null : String(info.id);
              if (attr === "name") return info.name == null ? null : String(info.name);
              if (typeof HOST.getAttribute === "function") return HOST.getAttribute(nodeIdx, attr);
              return null;
            };
          case "setAttribute":
            return (name, value) => {
              const attr = String(name);
              if (attr === "value") {
                pendingValue = String(value);
                hasPendingValue = true;
                hostQueueValue(nodeIdx, pendingValue);
              } else if (attr === "style") {
                unsupported("setAttribute('style')", "Use the style facade so each supported property can be mapped to a UI-AI runtime patch.");
              } else {
                unsupported("setAttribute(" + attr + ")", "Only value and the explicitly mapped runtime properties are mutable.");
              }
              scheduleCommit();
            };
          case "addEventListener":
            return (eventType, callback) => {
              const eventName = String(eventType);
              const unsubscribe = registerHandler(key, eventName, callback);
              let listeners = listenerSet.get(eventName);
              if (!listeners) {
                listeners = new Map();
                listenerSet.set(eventName, listeners);
              }
              const token = listenerSequence++;
              listeners.set(token, { callback, unsubscribe });
              listenerIds.set(callback, token);
            };
          case "removeEventListener":
            return (eventType, callback) => {
              const listeners = listenerSet.get(String(eventType));
              const token = listenerIds.get(callback);
              const item = token == null ? null : listeners && listeners.get(token);
              if (item) {
                item.unsubscribe();
                listeners.delete(token);
              }
            };
          case "click":
            return () => {
              if (typeof HOST.dispatchClick === "function") HOST.dispatchClick(nodeIdx);
            };
          case "focus":
          case "blur":
            return () => {
              if (typeof HOST.setFocused === "function") HOST.setFocused(nodeIdx, property === "focus");
            };
          case "querySelector":
            return (selector) => queryLegacySelector(String(selector), nodeIdx);
          case "dispatchEvent":
            return (event) => {
              if (event && typeof HOST.dispatchSyntheticEvent === "function") {
                HOST.dispatchSyntheticEvent(nodeIdx, String(event.type));
              }
              return true;
            };
          case "toString": return () => "[UIAIElementFacade " + key + "]";
          case Symbol.toStringTag: return "UIAIElement";
          default: return undefined;
        }
      },
      set(_target, property, value) {
        switch (property) {
          case "value":
            pendingValue = String(value);
            hasPendingValue = true;
            hostQueueValue(nodeIdx, pendingValue);
            scheduleCommit();
            return true;
          case "textContent":
            pendingText = String(value);
            hasPendingText = true;
            hostQueueText(nodeIdx, pendingText);
            scheduleCommit();
            return true;
          case "innerHTML":
            if (typeof HOST.reconvertFragment === "function") {
              HOST.reconvertFragment(nodeIdx, String(value));
              scheduleCommit();
              return true;
            }
            unsupported("innerHTML", "The host must parse the fragment with Blink, build a BlinkFragmentSnapshot, then call convert_html_fragment in Rust.");
            break;
          case "id":
          case "name":
          case "tagName":
          case "nodeName":
            unsupported("element." + String(property), "Legacy identity is immutable after conversion.");
            break;
          default:
            return false;
        }
        return false;
      },
      has(_target, property) {
        return ["id", "name", "tagName", "nodeName", "value", "textContent",
          "style", "classList", "getBoundingClientRect", "addEventListener",
          "removeEventListener", "getAttribute", "setAttribute"].includes(property);
      },
    });
    return facade;
  }

  function getFacade(nodeIdx) {
    if (!Number.isInteger(nodeIdx) || nodeIdx < 0) return null;
    let facade = facades.get(nodeIdx);
    if (!facade) {
      facade = createFacade(nodeIdx);
      facades.set(nodeIdx, facade);
    }
    return facade;
  }

  function queryLegacySelector(selector, scopeNodeIdx) {
    if (scopeNodeIdx != null) {
      if (typeof HOST.queryLegacyDescendant !== "function") return null;
      const child = HOST.queryLegacyDescendant(scopeNodeIdx, selector);
      return child == null ? null : getFacade(Number(child));
    }
    const idMatch = /^#([A-Za-z_][\w:.-]*)$/.exec(selector);
    if (idMatch) {
      const index = hostResolveId(idMatch[1]);
      return index == null ? null : getFacade(Number(index));
    }

    const attrMatch = /^\[\s*([a-zA-Z_][\w:-]*)\s*(?:=\s*(?:"([^"]*)"|'([^']*)'|([^\]\s]+))\s*)?\]$/.exec(selector);
    if (attrMatch) {
      const name = attrMatch[1];
      if (name !== "name" && !name.startsWith("data-")) return null;
      const value = attrMatch[2] ?? attrMatch[3] ?? attrMatch[4] ?? null;
      const matches = hostQueryAttribute(name, value == null ? "" : value);
      if (!Array.isArray(matches) || matches.length === 0) return null;
      return getFacade(Number(matches[0]));
    }

    // Deliberately do not emulate the full CSS selector grammar.
    return null;
  }

  const originalQuerySelectorAll = typeof document !== "undefined" && document.querySelectorAll
    ? document.querySelectorAll.bind(document) : null;
  const originalAddEventListener = typeof document !== "undefined" && document.addEventListener
    ? document.addEventListener.bind(document) : null;
  const originalRemoveEventListener = typeof document !== "undefined" && document.removeEventListener
    ? document.removeEventListener.bind(document) : null;
  const documentListeners = new Map();

  installDeoptTraps();

  if (HOST.isLegacyPage && typeof document !== "undefined") {
    Object.defineProperty(document, "getElementById", {
      configurable: true,
      value(id) {
        const index = hostResolveId(String(id));
        return index == null ? null : getFacade(Number(index));
      },
    });

    Object.defineProperty(document, "querySelector", {
      configurable: true,
      value(selector) {
        const facade = queryLegacySelector(String(selector), null);
        return facade;
      },
    });

    if (originalAddEventListener) {
      Object.defineProperty(document, "addEventListener", {
        configurable: true,
        value(type, callback, options) {
          const eventType = String(type);
          if (SUPPORTED_EVENTS.has(eventType)) {
            const unsubscribe = registerHandler("*", eventType, callback);
            const token = listenerSequence++;
            documentListeners.set(token, { eventType, callback, unsubscribe, options });
            return;
          }
          // Event types outside the compatibility subset remain Blink events.
          return originalAddEventListener(type, callback, options);
        },
      });
    }

    if (originalRemoveEventListener) {
      Object.defineProperty(document, "removeEventListener", {
        configurable: true,
        value(type, callback, options) {
          const eventType = String(type);
          for (const [token, item] of documentListeners) {
            if (item.eventType === eventType && item.callback === callback) {
              item.unsubscribe();
              documentListeners.delete(token);
              return;
            }
          }
          originalRemoveEventListener(type, callback, options);
        },
      });
    }
  }

  function capturePreservedState(reason) {
    const formValues = Object.create(null);
    if (IS_LEGACY_PAGE && originalQuerySelectorAll) {
      for (const element of originalQuerySelectorAll("input,textarea,select")) {
        const id = element.id ? String(element.id) : "";
        const name = element.name ? String(element.name) : "";
        const key = id || name;
        if (!key) continue;
        formValues[key] = String(element.value ?? "");
      }
    }
    const active = typeof document !== "undefined" ? document.activeElement : null;
    const selectionStart = active && typeof active.selectionStart === "number"
      ? active.selectionStart : null;
    const selectionEnd = active && typeof active.selectionEnd === "number"
      ? active.selectionEnd : null;
    return JSON.stringify({
      reason: String(reason || "unsupported DOM mutation"),
      formValues,
      scrollX: Number(globalThis.scrollX) || 0,
      scrollY: Number(globalThis.scrollY) || 0,
      focusedElementId: active && active.id ? String(active.id) : null,
      selectionStart,
      selectionEnd,
    });
  }

  Object.defineProperty(globalThis, "__uiaiCapturePreservedState", {
    configurable: false,
    enumerable: false,
    value: capturePreservedState,
  });

  // A convenient explicit entry point for native pages. Converted legacy
  // pages use the same uiai API plus the document/facade compatibility layer.
  Object.defineProperty(globalThis, "__uiaiReady", {
    configurable: false,
    enumerable: false,
    value: true,
  });
})();
