/** /login: username and password, the lockout wait, and the bootstrap notice while no account exists. */
(() => {
  'use strict';
  const $ = (id) => document.getElementById(id);
  const params = new URLSearchParams(location.search);
  const next = API.safeNext(params.get('next') || '/desk');
  let lockTimer = null;

  function show(which) {
    for (const id of ['checking', 'setup', 'login-form', 'down']) $(id).hidden = id !== which;
    if (which === 'login-form') ($('login-user').value ? $('login-pass') : $('login-user')).focus();
  }

  function after(user) {
    // A temporary password must be replaced before anything else works.
    location.replace(user && user.must_change_password ? '/account#password' : next);
  }

  function waitText(secs) {
    if (secs >= 90) return `${Math.ceil(secs / 60)} minutes`;
    return `${secs} second${secs === 1 ? '' : 's'}`;
  }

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
        ? "Can't reach the desk server. Make sure it is running, then try again."
        : `The desk server had a problem (${err.message}).`;
      show('down');
    }
  }

  $('login-form').addEventListener('submit', async (e) => {
    e.preventDefault();
    const username = $('login-user').value.trim();
    const password = $('login-pass').value;
    $('login-error').textContent = '';
    if (!username || !password) { $('login-error').textContent = 'Enter your username and password.'; return; }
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
      else if (err.status === 401) $('login-error').textContent = 'Wrong username or password.';
      else if (err.network) $('login-error').textContent = err.message;
      else if (err.status === 403) $('login-error').textContent = 'The sign-in was refused (this page and the desk address do not match). Open the desk from its own address and try again.';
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
