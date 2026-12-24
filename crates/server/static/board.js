// The board's filters apply as soon as one changes; without scripts, the form's button
// applies them.
for (const form of document.querySelectorAll("form[data-auto]")) {
  const button = form.querySelector("button");
  const address = () => `?${new URLSearchParams(new FormData(form))}`;
  // Opened as a link, not submitted: the page's form-action rule would stop the redirect
  // to the login page when the login has expired.
  const apply = () => location.assign(`${address()}#board`);
  // The choices the browser kept go in the address, so that going back to this page
  // shows these and not the ones made after it.
  if (!location.search) {
    history.replaceState(null, "", address() + location.hash);
  }
  // Arrow keys change a list one choice at a time, so with the keyboard the button applies.
  let keyboard = false;
  form.addEventListener("keydown", () => (keyboard = true));
  form.addEventListener("pointerdown", () => (keyboard = false));
  button.hidden = true;
  form.addEventListener("change", () => (keyboard ? (button.hidden = false) : apply()));
  form.addEventListener("submit", (event) => {
    event.preventDefault();
    apply();
  });
}
