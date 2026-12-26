// Resolve language variants against the actual deployment host and subdirectory.
for (const link of document.querySelectorAll('link[rel="alternate"][hreflang]')) {
  link.href = new URL(link.getAttribute('href'), document.baseURI).href;
}

const english = document.documentElement.lang === 'en';
const copy = english ? 'Copy' : 'Kopieren';
const language = document.querySelector('.language');
if (language) {
  const syncSection = () => {
    language.hash = location.hash;
  };
  syncSection();
  window.addEventListener('hashchange', syncSection);
}

for (const line of document.querySelectorAll('.line')) {
  const button = document.createElement('button');
  button.textContent = copy;
  button.setAttribute('aria-live', 'polite');
  line.append(button);
  let reset;
  button.onclick = async () => {
    const code = button.previousElementSibling;
    try {
      await navigator.clipboard.writeText(code.textContent);
      button.textContent = english ? 'Copied!' : 'Kopiert!';
    } catch {
      const range = document.createRange();
      range.selectNodeContents(code);
      const selection = window.getSelection();
      selection.removeAllRanges();
      selection.addRange(range);
      button.textContent = english ? 'Selected' : 'Markiert';
    }
    clearTimeout(reset);
    reset = setTimeout(() => button.textContent = copy, 1800);
  };
}
