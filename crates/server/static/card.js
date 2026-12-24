// Copies the opening prompt; without scripts, it can be opened and copied by hand.
const show = () => {
  for (const button of document.querySelectorAll("[data-prompt] button")) button.hidden = false;
};
show();
let copied;
document.addEventListener("refreshed", () => {
  show();
  // What was copied is no longer the prompt.
  for (const box of document.querySelectorAll("[data-prompt]")) {
    if (box.querySelector("pre").textContent !== copied) {
      box.querySelector("[role=status]").textContent = "";
    }
  }
});
document.addEventListener("click", async (event) => {
  const box = event.target.closest("[data-prompt] button")?.closest("[data-prompt]");
  if (!box) return;
  const [status, all, text] = ["[role=status]", "details", "pre"].map((s) => box.querySelector(s));
  copied = text.textContent;
  try {
    await navigator.clipboard.writeText(text.textContent);
    status.textContent = "已複製，貼到新的 session。";
  } catch {
    // The browser refused, or has no clipboard here: select the text to copy by hand.
    all.open = true;
    getSelection().selectAllChildren(text);
    status.textContent = "這裡不能自動複製，已選起全文，請手動複製。";
  }
});
