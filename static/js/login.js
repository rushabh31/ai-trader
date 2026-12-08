/**
 * /login: username and password (with show/hide), the lockout wait, and the first-run notice
 * while no account exists (docs/design/v5.md 5.3 Login). Owner: workstream D.
 */
(() => {
  'use strict';
  const $ = (id) => document.getElementById(id);
  const params = new URLSearchParams(location.search);
  const next = API.safeNext(params.get('next') || '/');
  const PATH = {
    eye: 'M2 12s4-7 10-7 10 7 10 7-4 7-10 7S2 12 2 12z M12 15a3 3 0 1 0 0-6 3 3 0 0 0 0 6z',
    eyeOff: 'M3 3l18 18 M10.6 5.1A10 10 0 0 1 12 5c6 0 10 7 10 7a17 17 0 0 1-3.2 3.9 M6.6 6.6A17 17 0 0 0 2 12s4 7 10 7a9.7 9.7 0 0 0 5.4-1.6 M9.9 9.9a3 3 0 0 0 4.2 4.2',
    moon: 'M12 3a9 9 0 1 0 9 9 7 7 0 0 1-9-9z',
    sun: 'M12 16a4 4 0 1 0 0-8 4 4 0 0 0 0 8z M12 2v2 M12 20v2 M2 12h2 M20 12h2 M4.9 4.9l1.4 1.4 M17.7 17.7l1.4 1.4 M4.9 19.1l1.4-1.4 M17.7 6.3l1.4-1.4',
  };
  const svg = (k) => `<svg viewBox="0 0 24 24" aria-hidden="true" focusable="false"><path d="${PATH[k]}"/></svg>`;
  let lockTimer = null;

  $('brand-name').textContent = Brand.name;
  $('tagline').textContent = Brand.tagline;
  $('setup-cmd').textContent = `${Brand.cli} user add <name>`;
  Brand.setTitle('Sign in');

  // Theme toggle (top right).
  const themeBtn = $('theme-btn');
  const paintTheme = () => {
    const dark = document.documentElement.dataset.theme === 'dark';
    themeBtn.innerHTML = svg(dark ? 'sun' : 'moon');
    themeBtn.setAttribute('aria-label', dark ? 'Switch to the light theme' : 'Switch to the dark theme');
  };
  paintTheme();
  themeBtn.addEventListener('click', () => Theme.toggle());
  window.addEventListener('themechange', paintTheme);

  // Show or hide the password.
  const eye = $('login-eye');
  const paintEye = () => {
    const shown = $('login-pass').type === 'text';
    eye.innerHTML = svg(shown ? 'eyeOff' : 'eye');
    eye.setAttribute('aria-label', shown ? 'Hide password' : 'Show password');
    eye.setAttribute('aria-pressed', String(shown));
  };
  paintEye();
  eye.addEventListener('click', () => { const p = $('login-pass'); p.type = p.type === 'password' ? 'text' : 'password'; paintEye(); p.focus(); });

  function show(which) {
    for (const id of ['checking', 'setup', 'login-form', 'down']) $(id).hidden = id !== which;
    $('auth-title').textContent = { setup: 'Set up', down: 'Server unreachable' }[which] || 'Sign in';
    if (which === 'login-form') ($('login-user').value ? $('login-pass') : $('login-user')).focus();
  }

  function after(user) {
    // A temporary password must be replaced before anything else works.
    location.replace(user && user.must_change_password ? '/settings#password' : next);
  }

  const waitText = (secs) => (secs >= 90 ? `${Math.ceil(secs / 60)} minutes` : `${secs} second${secs === 1 ? '' : 's'}`);

  // Locked (per account or per address): count down, keep the button off until the wait is over.
  function locked(secs) {
    clearInterval(lockTimer);
    let left = Math.max(1, secs || 60);
    const go = $('login-go');
    const paint = () => {
      $('login-error').textContent = `Too many sign-in attempts. Try again in ${waitText(left)}.`;
      go.disabled = true;
      go.textContent = `Wait ${left}s`;
    };
    paint();
    lockTimer = setInterval(() => {
      left -= 1;
      if (left > 0) { paint(); return; }
      clearInterval(lockTimer);
      $('login-error').textContent = '';
      go.disabled = false;
      go.textContent = 'Sign in';
    }, 1000);
  }

  async function check() {
    show('checking');
    try {
      const s = await API.getSession(true);
      if (s.authenticated) { after(s.user); return; }
      if (s.setup_required) { show('setup'); return; }
      show('login-form');
    } catch (err) {
      $('down-msg').textContent = err.network
        ? `Can't reach the ${Brand.name} server. Make sure it is running, then try again.`
        : `The server had a problem (${err.message}).`;
      show('down');
    }
  }

  function invalid(on) {
    $('login-user').setAttribute('aria-invalid', String(on));
    $('login-pass').setAttribute('aria-invalid', String(on));
  }

  $('login-form').addEventListener('submit', async (e) => {
    e.preventDefault();
    const username = $('login-user').value.trim();
    const password = $('login-pass').value;
    $('login-error').textContent = '';
    invalid(false);
    if (!username || !password) { $('login-error').textContent = 'Enter your username and password.'; invalid(true); (username ? $('login-pass') : $('login-user')).focus(); return; }
    const go = $('login-go');
    go.disabled = true; go.textContent = 'Signing in…';
    let keepDisabled = false;
    try {
      const data = await API.login(username, password);
      $('login-pass').value = '';
      keepDisabled = true;
      after(data.user);
    } catch (err) {
      $('login-pass').value = '';
      if (err.status === 429) { keepDisabled = true; locked(err.retryAfter); }
      else if (err.status === 401) { $('login-error').textContent = 'Wrong username or password.'; invalid(true); }
      else if (err.network) $('login-error').textContent = err.message;
      else if (err.status === 403) $('login-error').textContent = 'The sign-in was refused (this page and the server address do not match). Open the app from its own address and try again.';
      else $('login-error').textContent = err.message || 'Sign-in failed.';
      $('login-pass').focus();
    } finally {
      if (!keepDisabled) { go.disabled = false; go.textContent = 'Sign in'; }
    }
  });

  $('setup-reload').addEventListener('click', check);
  $('down-retry').addEventListener('click', check);
  check();
})();
