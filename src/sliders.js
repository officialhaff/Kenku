// Range inputs: the filled part (from the minimum to the thumb) is painted by
// `styles.css` in the slider colour; the percentage comes from a custom property,
// which is the only piece CSS cannot work out on its own.
//
// Imported for its side effect: dragging any slider in either window repaints it.
// `paintSliders()` is for the values that are set from code - the stats poll writes
// the monitor level back into the slider, and a programmatic `value =` fires no
// `input` event.

/// Repaints one slider: the filled part, and the percentage readout next to it when
/// the markup offers one (`<span id="<slider id>-value">`).
///
/// Both go through here on purpose - a value restored from the engine or written by a
/// poll would otherwise leave the readout showing what the slider used to be.
export function paintSlider(slider) {
  const min = Number(slider.min);
  const max = Number(slider.max);
  const value = Number(slider.value);
  const percent = max > min ? ((value - min) / (max - min)) * 100 : 0;
  slider.style.setProperty("--fill", `${percent.toFixed(2)}%`);
  const readout = slider.id ? document.getElementById(`${slider.id}-value`) : null;
  if (!readout) return;
  // A slider may name its unit (`data-unit="dB"`): a level in dB is not a share of a
  // range, so its readout prints a signed number with one decimal instead of `42%`.
  const unit = slider.dataset.unit;
  if (unit) {
    readout.textContent = `${value > 0 ? "+" : ""}${value.toFixed(1)} ${unit}`;
  } else {
    readout.textContent = `${Math.round(value)}%`;
  }
}

/// Repaints every slider under `root` (the whole document by default).
export function paintSliders(root = document) {
  for (const slider of root.querySelectorAll('input[type="range"]')) paintSlider(slider);
}

document.addEventListener(
  "input",
  (event) => {
    const target = event.target;
    if (target instanceof HTMLInputElement && target.type === "range") paintSlider(target);
  },
  true,
);

// The first paint: values restored from storage are already in the elements.
if (document.readyState === "loading") {
  document.addEventListener("DOMContentLoaded", () => paintSliders());
} else {
  paintSliders();
}
