-- SPDX-License-Identifier: Apache-2.0
-- Schema v9 (ADR-0034, ISO templates slice 2): the serial console password of
-- an ISO template with a login. Kept apart from the template's record and its
-- config, so no view, log or report can carry it; gone with the template.

CREATE TABLE template_logins (
    template_id TEXT PRIMARY KEY REFERENCES templates(id) ON DELETE CASCADE,
    password TEXT NOT NULL
);
