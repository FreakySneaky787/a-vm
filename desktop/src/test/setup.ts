// SPDX-License-Identifier: Apache-2.0
// What jsdom lacks and the webviews have. react-resizable-panels measures its
// panels with a ResizeObserver; in tests nothing is ever resized.
class NoResizeObserver {
  observe() {}
  unobserve() {}
  disconnect() {}
}

if (!("ResizeObserver" in globalThis)) {
  (globalThis as { ResizeObserver?: unknown }).ResizeObserver = NoResizeObserver;
}
