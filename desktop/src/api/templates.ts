// SPDX-License-Identifier: Apache-2.0
// Templates (PHASE5_PLAN.md D13). A build is started, then followed by
// polling: `template.create` returns at once in state `building`.
import { call, type CallOptions } from "./avmd";
import type { CreateTemplate, LayerTemplate, TemplateFromVm, TemplateDeleted, TemplateView } from "./types";

export const templates = {
  list: (o?: CallOptions) => call<TemplateView[]>("template.list", {}, o),
  create: (req: CreateTemplate | LayerTemplate | TemplateFromVm) => call<TemplateView>("template.create", req),
  remove: (template: string) => call<TemplateDeleted>("template.delete", { template }),
};
