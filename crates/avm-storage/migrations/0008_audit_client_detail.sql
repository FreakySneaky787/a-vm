-- SPDX-License-Identifier: Apache-2.0
-- Schema v8 (ADR-0027, Phase 4 slice 2): who the client was beyond its kind,
-- e.g. the agent behind an MCP client as it named itself ('claude-code 2.1').
-- Shown to people; never used for decisions. NULL for other clients and for
-- events before v8.

ALTER TABLE audit_events ADD COLUMN client_detail TEXT;
