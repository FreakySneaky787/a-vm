// SPDX-License-Identifier: Apache-2.0
// What the form can ask the view for when a field names a picture. The form
// itself knows no file and no dialog.
import { createContext } from "react";

export interface PictureTools {
  /** A PNG file from the file dialog; `null` if it was cancelled. */
  choose: () => Promise<string | null>;
  /** Cuts one out of a picture of the screen. Missing if avmd is too old.
   * `one`: a click needs a picture that is there only once. */
  cut?: (field: { one: boolean; value: string }) => Promise<string | null>;
}

export const PictureToolsContext = createContext<PictureTools | null>(null);
