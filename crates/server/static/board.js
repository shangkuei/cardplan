// The board's filters apply as soon as one changes; without scripts, the form's button
// applies them.
for (const form of document.querySelectorAll("form[data-auto]")) {
  form.querySelector("button").hidden = true;
  // Opened as a link, not submitted: the page's form-action rule would stop the redirect
  // to the login page when the login has expired.
  form.addEventListener("change", () => {
    location.assign(`?${new URLSearchParams(new FormData(form))}#board`);
  });
}
