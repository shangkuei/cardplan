// The board's filters apply as soon as one changes; without scripts, the form's button
// applies them.
for (const form of document.querySelectorAll("form[data-auto]")) {
  form.querySelector("button").hidden = true;
  form.addEventListener("change", () => form.requestSubmit());
}
