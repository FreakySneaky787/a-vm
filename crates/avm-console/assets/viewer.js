// SPDX-License-Identifier: Apache-2.0
//
// A-VM console test page (ADR-0013). The RFB client is noVNC's library,
// which A-VM serves unmodified from the pinned release; this page only
// wires it to the session's WebSocket.

import RFB from './novnc/core/rfb.js';

const status = document.getElementById('status');
const cad = document.getElementById('cad');
const base = location.pathname.endsWith('/') ? location.pathname : location.pathname + '/';
const url = 'ws://' + location.host + base + 'websockify';
// Opened by the desktop application (`?app`), which has its own Reconnect.
const app = new URLSearchParams(location.search).has('app');
const again = app
    ? 'Use Reconnect in A-VM for a new session.'
    : 'Run `avm console` again for a new session.';

const rfb = new RFB(document.getElementById('screen'), url, { shared: true });
rfb.scaleViewport = true;
rfb.focusOnClick = true;

rfb.addEventListener('connect', () => {
    status.textContent = 'Connected';
    cad.disabled = false;
    rfb.focus();
});
rfb.addEventListener('desktopname', (e) => {
    document.title = e.detail.name + ' – A-VM console';
});
rfb.addEventListener('disconnect', (e) => {
    cad.disabled = true;
    status.textContent = (e.detail.clean ? 'Disconnected. ' : 'Connection lost. ') + again;
});
cad.addEventListener('click', () => rfb.sendCtrlAltDel());

// In the desktop application's frame: tell it the guest screen's size and
// this page's header height, so the frame can take the screen's shape
// instead of a fixed one. noVNC gives its canvas the screen's size.
if (app && window.parent !== window) {
    const canvas = document.querySelector('#screen canvas');
    const header = document.querySelector('header');
    let last = '';
    const report = () => {
        const { width, height } = canvas;
        if (!width || !height || width + 'x' + height === last) return;
        last = width + 'x' + height;
        window.parent.postMessage(
            { avmConsoleScreen: { width, height, header: header.offsetHeight } }, '*');
    };
    new MutationObserver(report).observe(canvas, { attributes: true, attributeFilter: ['width', 'height'] });
    report();
}
