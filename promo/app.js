(() => {
  const reduce = window.matchMedia('(prefers-reduced-motion: reduce)').matches;

  // Progressive reveal: content is visible by default; only after JS is ready
  // do we hide below-fold items. Items already in the first viewport are shown
  // immediately so a headless capture or a slow observer never blanks the hero.
  document.body.classList.add('js');
  const items = [...document.querySelectorAll('.reveal')];
  if ('IntersectionObserver' in window && !reduce) {
    const io = new IntersectionObserver((entries) => {
      for (const entry of entries) {
        if (entry.isIntersecting) {
          entry.target.classList.add('is-visible');
          io.unobserve(entry.target);
        }
      }
    }, { rootMargin: '0px 0px -8% 0px', threshold: 0.08 });
    items.forEach((el) => {
      const rect = el.getBoundingClientRect();
      if (rect.top < window.innerHeight * 0.92 && rect.bottom > 0) {
        el.classList.add('is-visible');
      } else {
        io.observe(el);
      }
    });
  } else {
    items.forEach((el) => el.classList.add('is-visible'));
  }

  // Nav gets a solid backdrop only after leaving the hero top.
  const nav = document.getElementById('nav');
  const setNav = () => nav.classList.toggle('scrolled', window.scrollY > 18);
  setNav();
  window.addEventListener('scroll', setNav, { passive: true });

  // Copy the install command, with a graceful fallback for file://.
  const copyButton = document.querySelector('[data-copy]');
  if (copyButton) {
    copyButton.addEventListener('click', async () => {
      const text = copyButton.dataset.copy;
      try {
        await navigator.clipboard.writeText(text);
      } catch {
        const area = document.createElement('textarea');
        area.value = text;
        area.setAttribute('readonly', '');
        area.style.position = 'fixed';
        area.style.opacity = '0';
        document.body.appendChild(area);
        area.select();
        document.execCommand('copy');
        area.remove();
      }
      const previous = copyButton.textContent;
      copyButton.textContent = '已复制';
      copyButton.classList.add('copied');
      window.setTimeout(() => {
        copyButton.textContent = previous;
        copyButton.classList.remove('copied');
      }, 1600);
    });
  }

  const year = document.getElementById('year');
  if (year) year.textContent = String(new Date().getFullYear());
})();
