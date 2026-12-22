// SPDX-License-Identifier: Apache-2.0
// A new VM from a template, from an ISO, or by importing a disk image. Each
// source is one avmd call (wizard.ts); adding an ISO to the catalog is its
// own visible step before it.
import { useEffect, useRef, useState } from "react";
import * as Dialog from "@radix-ui/react-dialog";
import { AvmdError, call } from "../../api/avmd";
import { pickFile } from "../../api/files";
import { templates } from "../../api/templates";
import type { MediaView, TemplateView, VmDetail } from "../../api/types";
import { media as catalog, vms } from "../../api/vms";
import {
  defaultsFor,
  emptyForm,
  guessGuestOs,
  nameFromIso,
  passwordToSet,
  hasLogin,
  proposedFirmware,
  requestFor,
  STANDARD_PASSWORD,
  startsAfterCreate,
  type Firmware,
  type Source,
  type WizardForm,
} from "./wizard";
import { vmTexts } from "./texts";
import "./vms.css";

/** avmd's code for a name or file already in use (`codes::CONFLICT`). */
const CONFLICT = -32011;

const w = {
  title: "New VM",
  sources: { template: "From a template", iso: "From an ISO", import: "Import a disk image" } as Record<Source, string>,
  name: "Name",
  os: "Guest OS",
  vcpus: "vCPUs (empty: default)",
  memory: "Memory (empty: default)",
  disk: "System disk size",
  diskOptional: "System disk size (empty: the template's)",
  template: "Template",
  liveIso: "Boots the ISO live; an empty 20 GiB disk is attached.",
  liveLoginBefore: "Log in as ",
  liveLoginAfter: " (from the ISO), with the live system's own password.",
  noTemplates: "No ready template yet. A template is a prepared base disk: build one once, then VMs from it are ready in seconds.",
  buildTemplate: "Build a template…",
  screen: "With a screen (console)",
  firmware: "Firmware",
  firmwareDefault: "Default for the guest OS",
  firmwareHint: "Secure Boot and TPM need a Linux host. On a Windows host, Windows 11 runs without them (an unsupported configuration).",
  start: "Start it and open its console",
  startOnly: "Start it",
  iso: "ISO",
  addIso: "Add an ISO…",
  adding: (path: string) => `Adding ${path} to the catalog; avmd checks its checksum, which can take a minute.`,
  image: "Image",
  choose: "Choose…",
  nothing: "No file chosen",
  importNote: "avmd copies the image into its data directory; a large image takes minutes. The image itself is only read.",
  working: "avmd is working on it; this window stays open until it is done.",
  create: "Create VM",
  creating: "Creating…",
  cancel: "Cancel",
  nameTaken: "This name is taken.",
};

/** The host runs Windows: the app and avmd are on the same machine. */
const WINDOWS_HOST = typeof navigator !== "undefined" && navigator.userAgent.includes("Windows");

/** What the wizard did: the new VM, whether to open its console, and why
 * it could not be started, if it could not. */
export interface Created {
  id: string;
  /** The VM's name, for messages. */
  name: string;
  openConsole: boolean;
  startError?: string;
  /** Set this password for `user` once the guest is ready. */
  password?: { value: string; user: string };
}

export function NewVmWizard({
  onClose,
  onCreated,
  onOpenTemplates,
}: {
  onClose: () => void;
  onCreated: (created: Created) => void;
  /** Shows the templates view, to build one. */
  onOpenTemplates?: () => void;
}) {
  // An ISO first, as in VirtualBox; with a ready template the wizard
  // switches to it once the list is there.
  const [form, setForm] = useState<WizardForm>({ ...emptyForm, source: "iso" });
  const [ready, setReady] = useState<TemplateView[]>([]);
  // The account a VM from the chosen template logs in with.
  const chosen = ready.find((x) => x.name === form.template);
  const templateUser = chosen?.guest_user ?? "avm";
  // An ISO template's VMs boot the ISO as it is: no login to set.
  const liveIso = form.source === "template" && chosen?.kind === "live_iso";
  const login = hasLogin(form, liveIso);
  const [templateError, setTemplateError] = useState<string | null>(null);
  const sourceTouched = useRef(false);
  const [isos, setIsos] = useState<MediaView[]>([]);
  const [adding, setAdding] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<{ message: string; name?: boolean } | null>(null);
  const set = (patch: Partial<WizardForm>) => setForm((f) => ({ ...f, ...patch }));

  useEffect(() => {
    templates.list().then(
      (all) => {
        const r = all.filter((x) => x.state === "ready");
        setReady(r);
        if (r.length > 0 && !sourceTouched.current) setForm((f) => ({ ...f, source: "template" }));
      },
      (e: unknown) => {
        setReady([]);
        setTemplateError(e instanceof Error ? e.message : String(e));
      },
    );
    catalog.list().then(setIsos, () => setIsos([]));
  }, []);

  /** Switches the guest OS; a firmware the user did not pick follows it. */
  const forGuest = (guestOs: WizardForm["guestOs"], f: WizardForm): WizardForm => {
    const proposed = proposedFirmware(f.guestOs, WINDOWS_HOST);
    const firmware = f.firmware === proposed ? proposedFirmware(guestOs, WINDOWS_HOST) : f.firmware;
    return { ...f, guestOs, firmware };
  };
  const placeholders = defaultsFor(form.guestOs);

  /** An ISO was chosen: its name suggests the guest OS and the VM's name. */
  const chooseIso = (m: MediaView) =>
    setForm((f) => {
      const g = forGuest(guessGuestOs(`${m.name} ${m.path}`), { ...f, media: m.id });
      return f.name.trim() ? g : { ...g, name: nameFromIso(m.name || m.path.split(/[\\/]/).pop() || "") };
    });

  const request = requestFor(form, liveIso);
  // A long call (adding an ISO, importing an image) is not cancelled by
  // closing the window, so the wizard stays until it is over.
  const working = busy || adding !== null;

  const addIso = async () => {
    const path = await pickFile("iso");
    if (!path) return;
    setAdding(path);
    setError(null);
    try {
      const added = await call<MediaView>("media.add", { path });
      setIsos((list) => [...list, added]);
      chooseIso(added);
    } catch (e) {
      // Already in the catalog: use that entry.
      if (e instanceof AvmdError && e.code === CONFLICT) {
        const all = await catalog.list().catch(() => [] as MediaView[]);
        const same = all.find((m) => m.path === path);
        if (same) {
          setIsos(all);
          chooseIso(same);
          return;
        }
      }
      setError({ message: e instanceof Error ? e.message : String(e) });
    } finally {
      setAdding(null);
    }
  };

  const chooseImage = async () => {
    const path = await pickFile("image");
    if (path) set({ image: path });
  };

  const create = () => {
    if ("error" in request || busy) return;
    setBusy(true);
    setError(null);
    call<VmDetail>(request.method, request.params).then(
      async (vm) => {
        let startError: string | undefined;
        const starts = startsAfterCreate(form, liveIso);
        if (starts) {
          try {
            await vms.start(vm.id);
          } catch (e) {
            startError = e instanceof Error ? e.message : String(e);
          }
        }
        setBusy(false);
        const password = passwordToSet(form, liveIso);
        onCreated({
          id: vm.id,
          name: form.name.trim(),
          openConsole: starts && (form.screen || liveIso) && !startError,
          startError,
          ...(password && !startError ? { password: { value: password, user: vm.guest?.user ?? templateUser } } : {}),
        });
        onClose();
      },
      (e: unknown) => {
        setBusy(false);
        const conflict = e instanceof AvmdError && e.code === CONFLICT && /name|exists|taken/i.test(e.message);
        setError({ message: e instanceof Error ? e.message : String(e), name: conflict });
      },
    );
  };

  return (
    <Dialog.Root open onOpenChange={(o) => !o && !working && onClose()}>
      <Dialog.Portal>
        <Dialog.Overlay className="dialog-overlay" />
        <Dialog.Content className="dialog" aria-describedby={undefined}>
          <Dialog.Title className="dialog-title">{w.title}</Dialog.Title>
          <form
            className="dialog-body form"
            onSubmit={(e) => {
              e.preventDefault();
              create();
            }}
          >
            <fieldset className="choices">
              {(["iso", "template", "import"] as Source[]).map((s) => (
                <label key={s} className="check">
                  <input
                    type="radio"
                    name="source"
                    checked={form.source === s}
                    onChange={() => {
                      sourceTouched.current = true;
                      set({ source: s });
                    }}
                  />{" "}
                  {w.sources[s]}
                </label>
              ))}
            </fieldset>
            <label>
              {w.name}
              <input
                value={form.name}
                aria-invalid={error?.name ? true : undefined}
                aria-describedby={error?.name ? "wizard-name-error" : undefined}
                onChange={(e) => set({ name: e.target.value })}
              />
            </label>
            {error?.name && (
              <span id="wizard-name-error" className="issue">
                {w.nameTaken} <span className="mono">{error.message}</span>
              </span>
            )}

            {form.source === "template" &&
              (templateError ? (
                <p className="issue mono">{templateError}</p>
              ) : ready.length === 0 ? (
                <>
                  <p className="muted">{w.noTemplates}</p>
                  {onOpenTemplates && (
                    <button
                      type="button"
                      onClick={() => {
                        onClose();
                        onOpenTemplates();
                      }}
                    >
                      {w.buildTemplate}
                    </button>
                  )}
                </>
              ) : (
                <label>
                  {w.template}
                  <select value={form.template} onChange={(e) => set({ template: e.target.value })}>
                    <option value="">—</option>
                    {ready.map((x) => (
                      <option key={x.id} value={x.name}>
                        {x.name} ({x.guest_os})
                      </option>
                    ))}
                  </select>
                </label>
              ))}

            {liveIso && <p className="muted">{w.liveIso}</p>}
            {liveIso && chosen?.login_user && (
              <p className="muted">
                {w.liveLoginBefore}
                <span className="mono">{chosen.login_user}</span>
                {w.liveLoginAfter}
              </p>
            )}

            {login && ready.length > 0 && (
              <fieldset className="choices" data-testid="wizard-login">
                <legend>{vmTexts.password.loginTitle}</legend>
                <p>
                  {vmTexts.password.user} <strong className="mono">{templateUser}</strong>
                </p>
                <label className="check">
                  <input type="radio" name="login" checked={form.login === "standard"} onChange={() => set({ login: "standard" })} />{" "}
                  {vmTexts.password.standard} <span className="mono">{STANDARD_PASSWORD}</span>
                </label>
                <label className="check">
                  <input type="radio" name="login" checked={form.login === "own"} onChange={() => set({ login: "own" })} />{" "}
                  {vmTexts.password.own}
                </label>
                {form.login === "own" && (
                  <>
                    <label>
                      {vmTexts.password.field}
                      <input
                        type="password"
                        autoComplete="new-password"
                        value={form.password}
                        onChange={(e) => set({ password: e.target.value })}
                      />
                    </label>
                    <label>
                      {vmTexts.password.repeat}
                      <input
                        type="password"
                        autoComplete="new-password"
                        value={form.passwordRepeat}
                        onChange={(e) => set({ passwordRepeat: e.target.value })}
                      />
                    </label>
                    <p className="muted">{vmTexts.password.layout}</p>
                  </>
                )}
                <p className="muted">{vmTexts.password.wizardHint}</p>
              </fieldset>
            )}

            {form.source === "iso" && (
              <>
                <label>
                  {w.iso}
                  <select
                    value={form.media}
                    onChange={(e) => {
                      const m = isos.find((x) => x.id === e.target.value);
                      if (m) chooseIso(m);
                      else set({ media: "" });
                    }}
                    disabled={adding !== null}
                  >
                    <option value="">—</option>
                    {isos.map((x) => (
                      <option key={x.id} value={x.id}>
                        {x.name}
                      </option>
                    ))}
                  </select>
                </label>
                <button type="button" onClick={() => void addIso()} disabled={adding !== null}>
                  {w.addIso}
                </button>
                {adding && <p className="muted mono">{w.adding(adding)}</p>}
              </>
            )}

            {form.source === "import" && (
              <div className="file-field">
                <span>{w.image}</span>
                <span className="mono" data-testid="chosen-image">
                  {form.image || w.nothing}
                </span>
                <button type="button" onClick={() => void chooseImage()}>
                  {w.choose}
                </button>
                <span className="muted">{w.importNote}</span>
              </div>
            )}

            {form.source !== "template" && (
              <label>
                {w.os}
                <select
                  value={form.guestOs}
                  onChange={(e) => {
                    const guestOs = e.target.value as WizardForm["guestOs"];
                    setForm((f) => forGuest(guestOs, f));
                  }}
                >
                  <option value="linux">linux</option>
                  <option value="windows11">windows11</option>
                </select>
              </label>
            )}
            {form.source !== "template" && (
              <label>
                {w.firmware}
                <select value={form.firmware} onChange={(e) => set({ firmware: e.target.value as Firmware })}>
                  <option value="">{w.firmwareDefault}</option>
                  {Object.entries(vmTexts.firmware).map(([value, label]) => (
                    <option key={value} value={value}>
                      {label}
                    </option>
                  ))}
                </select>
                {form.guestOs === "windows11" && WINDOWS_HOST && <span className="muted">{w.firmwareHint}</span>}
              </label>
            )}
            <label>
              {w.vcpus}
              <input
                value={form.vcpus}
                inputMode="numeric"
                placeholder={form.source !== "template" ? placeholders.vcpus : undefined}
                onChange={(e) => set({ vcpus: e.target.value })}
              />
            </label>
            <label>
              {w.memory}
              <input
                value={form.memory}
                placeholder={form.source !== "template" ? placeholders.memory : undefined}
                onChange={(e) => set({ memory: e.target.value })}
              />
              <span className="muted">{vmTexts.memoryHint}</span>
            </label>
            {form.source !== "import" && (
              <label>
                {form.source === "template" ? w.diskOptional : w.disk}
                <input
                  value={form.disk}
                  placeholder={form.source === "iso" ? placeholders.disk : undefined}
                  onChange={(e) => set({ disk: e.target.value })}
                />
              </label>
            )}

            <label className="check">
              <input
                type="checkbox"
                checked={form.screen || liveIso}
                disabled={liveIso}
                onChange={(e) => set({ screen: e.target.checked })}
              />{" "}
              {w.screen}
            </label>
            <label className="check">
              <input
                type="checkbox"
                checked={startsAfterCreate(form, liveIso)}
                disabled={login}
                onChange={(e) => set({ start: e.target.checked })}
              />{" "}
              {form.screen || liveIso ? w.start : w.startOnly}
            </label>
            {login && <p className="muted">{vmTexts.password.alwaysStarts}</p>}

            {"error" in request &&
              form.name.trim() !== "" &&
              !(form.source === "template" && ready.length === 0) && <p className="muted">{request.error}</p>}
            {working && <p className="muted">{w.working}</p>}
            {error && !error.name && (
              <p className="issue mono" role="alert">
                {error.message}
              </p>
            )}
            <div className="dialog-buttons">
              <Dialog.Close asChild>
                <button type="button" disabled={working}>
                  {w.cancel}
                </button>
              </Dialog.Close>
              <button type="submit" className="primary" disabled={"error" in request || working}>
                {busy ? w.creating : w.create}
              </button>
            </div>
          </form>
        </Dialog.Content>
      </Dialog.Portal>
    </Dialog.Root>
  );
}
