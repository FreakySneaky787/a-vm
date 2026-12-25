// SPDX-License-Identifier: Apache-2.0
// The path of a picture that a step waits for or a click aims at.
import { useContext, useEffect, useRef } from "react";
import { PictureToolsContext } from "./pictures";
import { suiteTexts } from "./texts";

const f = suiteTexts.form;

export function PictureField({ label, value, one = false, onChange }: { label: string; value: string; one?: boolean; onChange: (path: string) => void }) {
  const tools = useContext(PictureToolsContext);
  // The form can change while a dialog is open: the path goes into the
  // field as it is then, and nowhere once the field is gone.
  const latest = useRef<((path: string) => void) | null>(null);
  useEffect(() => {
    latest.current = onChange;
    return () => {
      latest.current = null;
    };
  }, [onChange]);
  const take = (from: Promise<string | null>) => void from.then((path) => path !== null && latest.current?.(path));
  return (
    <>
      <label>
        {label}
        <input className="mono" value={value} onChange={(e) => onChange(e.target.value)} />
      </label>
      {tools && (
        <button type="button" onClick={() => take(tools.choose())}>
          {f.choosePicture}
        </button>
      )}
      {tools?.cut && (
        <button type="button" onClick={() => take(tools.cut!({ one, value }))}>
          {f.cutPicture}
        </button>
      )}
    </>
  );
}
