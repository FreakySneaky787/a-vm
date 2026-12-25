// SPDX-License-Identifier: Apache-2.0
// Pictures of the screen, and the excerpts that suites look for. A picture
// comes from a running VM or from a run that has ended.
import { call } from "./avmd";
import type { VmSummary } from "./types";

/** avmd's error code for a file that is there already. */
export const CONFLICT = -32011;

/** `vm.screen`. */
export interface Screen {
  width: number;
  height: number;
  /** Names this picture for `picture.cut`; an older avmd gives none. */
  picture_id?: string;
  png_base64: string;
}

/** `test.picture`. */
export interface RunPicture {
  width: number;
  height: number;
  png_base64: string;
}

/** The picture to cut from: avmd keeps the last three of a running VM. */
export type CutFrom = { vm: string; picture: string } | { run: string; picture: string };

/** `picture.cut`. */
export interface Cut {
  width: number;
  height: number;
  /** In how many places the picture shows it; missing if that took too long. */
  places?: number;
  file?: string;
  png_base64: string;
}

export type Area = { x: number; y: number; width: number; height: number };

export const pictures = {
  /** With the VMs of tests that are running. */
  vms: () => call<VmSummary[]>("vm.list", { all: true }),
  screen: (vm: string) => call<Screen>("vm.screen", { vm, wait_still_secs: 0 }),
  ofRun: (run: string, picture: string) => call<RunPicture>("test.picture", { run, picture }),
  /** Without `file` nothing is written. */
  cut: (from: CutFrom, { x, y, width, height }: Area, file?: { file: string; replace: boolean }) =>
    call<Cut>("picture.cut", { from, area: [x, y, width, height], ...file }),
};
