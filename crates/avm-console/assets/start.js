// SPDX-License-Identifier: Apache-2.0
//
// Loads the viewer, which consists of more than fifty files. If one of them
// does not arrive, the browser runs none of them, and the page would say
// "Connecting…" for ever. Then this loads the page again. Nothing is lost
// by that: a session is used up only when the viewer connects.

const RELOADS = 3;

const params = new URLSearchParams(location.search);
// Opened by the desktop application (`?app`), which has its own Reconnect.
export const app = params.has('app');
export const again = app
    ? 'Use Reconnect in A-VM for a new session.'
    : 'Run `avm console` again for a new session.';

// The count is in the address, because a reload forgets everything else.
const reloads = Number(params.get('reload')) || 0;

import('./viewer.js').catch((e) => {
    console.error('the viewer did not load:', e);
    if (reloads < RELOADS) {
        params.set('reload', reloads + 1);
        setTimeout(() => location.replace('?' + params), 500);
    } else {
        document.getElementById('status').textContent =
            'The console could not be loaded. ' + again;
    }
});
