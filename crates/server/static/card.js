// Copies the opening prompt; without scripts, it can be opened and copied by hand.
for (const box of document.querySelectorAll("[data-prompt]")) {
  const [button, status, all, text] = ["button", "[role=status]", "details", "pre"].map((s) =>
    box.querySelector(s),
  );
  button.hidden = false;
  button.addEventListener("click", async () => {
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
}
