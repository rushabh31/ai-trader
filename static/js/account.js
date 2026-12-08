/**
 * Retired in v5 (workstream F): the old /account page is now /settings. This forwards there,
 * keeping the #fragment (desk-api.js sends a must-change-password user to /account#password).
 * Delete with account.html once /account is a server-side 303 redirect (workstream C).
 */
(() => {
  'use strict';
  const hash = /^#[a-z]+$/.test(location.hash) ? location.hash : '';
  location.replace(`/settings${hash}`);
})();
