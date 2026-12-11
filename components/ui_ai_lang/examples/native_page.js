// UI-AI native page: source is native_page.uiai.
(() => {
  "use strict";

  let count = Number(uiai.signals.get("count") ?? 0);
  let detailsVisible = Number(uiai.signals.get("detailsOpacity") ?? 0) > 0.5;

  const renderCount = (value) => {
    count = Number(value);
    uiai.nodes.setText("counter", String(count));
  };

  const setDetailsVisible = (visible) => {
    detailsVisible = Boolean(visible);
    uiai.signals.set("detailsOpacity", detailsVisible ? 1 : 0);
  };

  // Signal subscriptions are delivered after RuntimeState commits a frame batch.
  uiai.signals.subscribe("count", renderCount);
  uiai.signals.subscribe("detailsOpacity", (value) => {
    detailsVisible = Number(value) > 0.5;
  });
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
    setDetailsVisible(!detailsVisible);
  });

  // Layout reads the most recently committed LayoutResult; no DOM measurement.
  const panel = uiai.layout.getBox("counter-panel");
  console.log("UI-AI counter panel:", panel);
})();
