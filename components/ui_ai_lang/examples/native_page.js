// UI-AI native page: the scene graph is created from canonical UI-AI source.
(() => {
  "use strict";

  let count = Number(uiai.signals.get("count") ?? 0);

  const renderCount = (value) => {
    count = Number(value);
    uiai.nodes.setText("counter", String(count));
  };

  // Signal subscriptions are delivered after RuntimeState commits a frame batch.
  uiai.signals.subscribe("count", renderCount);
  renderCount(count);

  uiai.on("increment", "click", () => {
    uiai.signals.set("count", count + 1);
  });

  uiai.on("decrement", "click", () => {
    uiai.signals.set("count", Math.max(0, count - 1));
  });

  uiai.on("reset", "click", () => {
    uiai.signals.set("count", 0);
  });

  uiai.on("toggle-details", "click", () => {
    const visible = Boolean(uiai.signals.get("detailsVisible"));
    uiai.signals.set("detailsVisible", !visible);
  });

  // Layout reads the most recently committed LayoutResult; no DOM measurement.
  const panel = uiai.layout.getBox("counter-panel");
  console.log("UI-AI counter panel:", panel);
})();
