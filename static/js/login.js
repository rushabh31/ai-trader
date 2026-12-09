/**
 * /login (v8, docs/design/v8.md 2): a slim top bar with the Nine logo and the theme button, one
 * centred bordered form on the page background with username and password (with Show / Hide), one ink "Sign in" button that shows a spinner while the request
 * runs, the lockout wait, and the first-run notice while no account exists. After sign-in a
 * temporary password goes to /settings#password, anything else to ?next= (made safe by the API).
 * The page has no app shell and does not load ui.js.
 */
(() => {
  'use strict';
  const $ = (id) => document.getElementById(id);
  const params = new URLSearchParams(location.search);
  const next = API.safeNext(params.get('next') || '/');
  const PATH = {
    moon: 'M20 14.5A8.5 8.5 0 0 1 9.5 4a8.5 8.5 0 1 0 10.5 10.5z',
    sun: 'M12 8a4 4 0 1 1 0 8 4 4 0 0 1 0-8zM12 2v2M12 20v2M2 12h2M20 12h2M5 5l1.5 1.5M17.5 17.5 19 19M5 19l1.5-1.5M17.5 6.5 19 5',
  };
  const svg = (k) => `<svg class="icon" viewBox="0 0 24 24" aria-hidden="true" focusable="false"><path d="${PATH[k]}"/></svg>`;
  let lockTimer = null;

  $('brand-name').textContent = Brand.name;
  $('brand-name-side').textContent = Brand.name;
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
    eye.textContent = shown ? 'Hide' : 'Show';
    eye.setAttribute('aria-label', shown ? 'Hide password' : 'Show password');
    eye.setAttribute('aria-pressed', String(shown));
  };
  paintEye();
  eye.addEventListener('click', () => { const p = $('login-pass'); p.type = p.type === 'password' ? 'text' : 'password'; paintEye(); p.focus(); });

  const HEAD = {
    setup: ['Create the owner account', 'This desk has no accounts yet.'],
    down: ['Server unreachable', 'The sign-in page could not reach your desk.'],
    checking: ['Sign in to your desk', 'Checking your session…'],
  };
  function show(which) {
    for (const id of ['checking', 'setup', 'login-form', 'down']) $(id).hidden = id !== which;
    const [title, sub] = HEAD[which] || ['Sign in to your desk', 'This desk runs on your own machine.'];
    $('auth-title').textContent = title;
    $('auth-sub').textContent = sub;
    if (which === 'login-form') ($('login-user').value ? $('login-pass') : $('login-user')).focus();
  }

  function after(user) {
    // A temporary password must be replaced before anything else works.
    location.replace(user && user.must_change_password ? '/settings#password' : next);
  }

  const go = $('login-go');
  const status = (t) => { $('login-status').textContent = t || ''; };
  /** The button's three looks: ready, busy (spinner, label hidden) and locked (a countdown). */
  function button(state, label = 'Sign in') {
    go.classList.toggle('is-loading', state === 'busy');
    go.disabled = state !== 'ready';
    go.setAttribute('aria-busy', String(state === 'busy'));
    go.textContent = label;
  }

  const waitText = (secs) => (secs >= 90 ? `${Math.ceil(secs / 60)} minutes` : `${secs} second${secs === 1 ? '' : 's'}`);

  // Locked (per account or per address): count down, keep the button off until the wait is over.
  function locked(secs) {
    clearInterval(lockTimer);
    let left = Math.max(1, secs || 60);
    const paint = () => {
      $('login-error').textContent = `Too many sign-in attempts, so sign-in is paused for a while. Try again in ${waitText(left)}.`;
      button('locked', `Try again in ${waitText(left)}`);
    };
    paint();
    lockTimer = setInterval(() => {
      left -= 1;
      if (left > 0) { paint(); return; }
      clearInterval(lockTimer);
      $('login-error').textContent = '';
      button('ready');
      status('You can sign in again.');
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
    button('busy');
    status('Signing in…');
    let keepDisabled = false;
    try {
      const data = await API.login(username, password);
      $('login-pass').value = '';
      keepDisabled = true;
      status('Signed in. Opening your desk…');
      after(data.user);
    } catch (err) {
      $('login-pass').value = '';
      status('');
      if (err.status === 429) { keepDisabled = true; locked(err.retryAfter); }
      else if (err.status === 401) { $('login-error').textContent = 'Wrong username or password.'; invalid(true); }
      else if (err.network) $('login-error').textContent = err.message;
      else if (err.status === 403) $('login-error').textContent = 'The sign-in was refused because this page and the server address do not match. Open the app from its own address and try again.';
      else $('login-error').textContent = err.message ? `Sign-in did not work: ${err.message}` : 'Sign-in did not work. Try again.';
      $('login-pass').focus();
    } finally {
      if (!keepDisabled) button('ready');
    }
  });

  $('setup-reload').addEventListener('click', check);
  $('down-retry').addEventListener('click', check);
  check();
})();
