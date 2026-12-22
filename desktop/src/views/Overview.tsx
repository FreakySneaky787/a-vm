// SPDX-License-Identifier: Apache-2.0
// Slice 1's only view: avmd's version and the doctor checks.
import { useEffect, useState } from "react";
import { avmd } from "../api/avmd";
import type { DoctorReport, VersionServer } from "../api/types";
import "./Overview.css";

type State =
  | { phase: "loading" }
  | { phase: "loaded"; version: VersionServer; doctor: DoctorReport }
  | { phase: "error"; message: string };

export function Overview() {
  const [state, setState] = useState<State>({ phase: "loading" });

  useEffect(() => {
    let live = true;
    (async () => {
      try {
        const version = await avmd.version();
        const doctor = await avmd.doctor();
        if (live) setState({ phase: "loaded", version, doctor });
      } catch (e) {
        if (live)
          setState({ phase: "error", message: e instanceof Error ? e.message : String(e) });
      }
    })();
    return () => {
      live = false;
    };
  }, []);

  if (state.phase === "loading") {
    return <p className="overview-status">Connecting to avmd…</p>;
  }
  if (state.phase === "error") {
    return (
      <p className="overview-error" role="alert" data-testid="avmd-error">
        {state.message}
      </p>
    );
  }
  const { version, doctor } = state;
  return (
    <section className="overview">
      <p data-testid="avmd-version">
        avmd {version.server_version}, protocol {version.protocol}
      </p>
      <p data-testid="doctor-summary">
        {doctor.ok
          ? "A-VM can run VMs on this host."
          : "A-VM cannot run VMs yet; see the checks below."}
      </p>
      <table className="doctor">
        <thead>
          <tr>
            <th scope="col">Status</th>
            <th scope="col">Check</th>
            <th scope="col">Result</th>
          </tr>
        </thead>
        <tbody>
          {doctor.checks.map((c) => (
            <tr key={c.name} data-testid="doctor-check">
              <td data-testid="doctor-status" className={`status-${c.status}`}>
                {c.status}
              </td>
              <td>{c.name}</td>
              <td>
                <div>{c.summary}</div>
                {c.hint ? <div className="hint">{c.hint}</div> : null}
              </td>
            </tr>
          ))}
        </tbody>
      </table>
    </section>
  );
}
