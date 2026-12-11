// HTML+CSS page converted by Blink -> BlinkPageSnapshot -> UI-AI.
(() => {
  "use strict";

  const counter = document.getElementById("counter");
  const increment = document.getElementById("increment");
  const decrement = document.getElementById("decrement");
  const form = document.getElementById("profile-form");
  const nameInput = document.querySelector('[name="displayName"]');
  const status = document.querySelector("[data-role='status']");

  let count = Number(counter.textContent || "0");

  const render = () => {
    counter.textContent = String(count);
    counter.style.opacity = count > 0 ? "1" : "0.72";
    // Supported transform subset is mapped to translate/rotate/scale patches.
    counter.style.transform = "translateY(0px) scale(1)";
  };

  increment.addEventListener("click", () => {
    count += 1;
    render();
  });

  decrement.addEventListener("click", () => {
    count = Math.max(0, count - 1);
    render();
  });

  nameInput.addEventListener("input", (event) => {
    status.textContent = "Editing: " + String(event.value ?? nameInput.value);
  });

  form.addEventListener("submit", (event) => {
    // The Rust event bridge delivers the form's submit action to this listener.
    status.textContent = "Submitted for " + nameInput.value;
  });

  // classList is a scene patch. If a class has no ClassStateMap entry,
  // the runtime conservatively requests a layout recomputation.
  counter.classList.toggle("highlight", true);

  const rect = counter.getBoundingClientRect();
  console.log("Converted counter box:", rect.x, rect.y, rect.width, rect.height);

  // The supported selector subset is #id, [name] and [data-*].
  const statusAgain = document.querySelector('[data-role="status"]');
  if (statusAgain) statusAgain.textContent = "Ready";
})();
