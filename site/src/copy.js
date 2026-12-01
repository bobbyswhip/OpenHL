// Copy buttons: each copies the text field beside it.
for (const b of document.querySelectorAll('.copy-btn')) {
  b.addEventListener('click', async () => {
    const field = b.parentElement.querySelector('input, code');
    const text = field.value ?? field.textContent;
    try { await navigator.clipboard.writeText(text); b.textContent = 'Copied'; }
    catch { field.select?.(); }
  });
}
