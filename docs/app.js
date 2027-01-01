(() => {
  'use strict';

  const header = document.getElementById('site-header');
  const menuToggle = document.getElementById('menu-toggle');
  const mobileNav = document.getElementById('mobile-nav');
  const filterBtns = Array.from(document.querySelectorAll('.filter-btn'));
  const hotkeyRows = Array.from(document.querySelectorAll('#hotkey-body tr'));
  const copyEmailBtn = document.getElementById('copy-email');

  // Header scroll separation
  function onScroll() {
    if (!header) return;
    header.classList.toggle('is-scrolled', window.scrollY > 16);
  }

  window.addEventListener('scroll', onScroll, { passive: true });
  onScroll();

  // Mobile menu
  if (menuToggle && mobileNav) {
    menuToggle.addEventListener('click', () => {
      const open = menuToggle.getAttribute('aria-expanded') !== 'true';
      menuToggle.setAttribute('aria-expanded', String(open));
      mobileNav.hidden = !open;
    });

    mobileNav.querySelectorAll('a').forEach((link) => {
      link.addEventListener('click', () => {
        menuToggle.setAttribute('aria-expanded', 'false');
        mobileNav.hidden = true;
      });
    });
  }

  // Hotkey filter
  filterBtns.forEach((btn) => {
    btn.addEventListener('click', () => {
      const scope = btn.dataset.filter;
      filterBtns.forEach((item) => {
        item.setAttribute('aria-selected', String(item === btn));
      });
      hotkeyRows.forEach((row) => {
        const scopes = (row.dataset.scope || '').split(' ');
        row.hidden = scope !== 'all' && !scopes.includes(scope);
      });
    });
  });

  // Copy email helper
  if (copyEmailBtn) {
    copyEmailBtn.addEventListener('click', async () => {
      const email = copyEmailBtn.dataset.email || 'domino1600@proton.me';
      try {
        await navigator.clipboard.writeText(email);
        copyEmailBtn.textContent = 'Copied domino1600@proton.me';
      } catch {
        copyEmailBtn.textContent = email;
      }
      window.setTimeout(() => {
        copyEmailBtn.textContent = 'Copy email address';
      }, 2400);
    });
  }

  // Resolve the latest Windows release asset dynamically across the PostalPro -> PostalAce
  // transition so downloads never 404 before or after the GitHub repo rename / next release.
  const downloadLinks = Array.from(document.querySelectorAll('[data-download-windows]'));
  const repoLinks = Array.from(document.querySelectorAll('[data-repo-link]'));
  const REPO_CANDIDATES = ['KingDomino/PostalAce', 'KingDomino/PostalPro'];
  const PREFERRED_ASSETS = ['PostalAce-windows-x64.exe', 'PostalPro-windows-x64.exe'];

  async function resolveLatestRelease() {
    for (const repo of REPO_CANDIDATES) {
      try {
        const resp = await fetch(`https://api.github.com/repos/${repo}/releases/latest`, {
          headers: { Accept: 'application/vnd.github+json' },
        });
        if (!resp.ok) continue;
        const data = await resp.json();
        const assets = Array.isArray(data.assets) ? data.assets : [];
        let chosen = null;
        for (const name of PREFERRED_ASSETS) {
          chosen = assets.find((a) => a && a.name === name && typeof a.browser_download_url === 'string');
          if (chosen) break;
        }
        const repoUrl = typeof data.html_url === 'string'
          ? data.html_url.replace(/\/releases\/tag\/.*$/, '')
          : `https://github.com/${repo}`;
        if (repoUrl.startsWith('https://github.com/')) {
          repoLinks.forEach((link) => {
            link.href = repoUrl;
          });
        }
        if (chosen && chosen.browser_download_url.startsWith('https://github.com/')) {
          downloadLinks.forEach((link) => {
            link.href = chosen.browser_download_url;
            link.setAttribute('download', chosen.name);
          });
          return chosen.browser_download_url;
        }
      } catch {
        // Network / rate-limit fallback: keep the static working href intact.
      }
    }
    return null;
  }

  if (downloadLinks.length > 0) {
    let resolved = false;
    const resolution = resolveLatestRelease().finally(() => {
      resolved = true;
    });

    downloadLinks.forEach((link) => {
      link.addEventListener('click', (event) => {
        if (resolved || event.metaKey || event.ctrlKey || event.shiftKey || event.altKey) {
          return;
        }
        event.preventDefault();
        const fallbackHref = link.href;
        const timeout = new Promise((r) => window.setTimeout(() => r(null), 1200));
        Promise.race([resolution, timeout]).then((resolvedUrl) => {
          window.location.assign(resolvedUrl || fallbackHref);
        });
      });
    });
  }
})();
