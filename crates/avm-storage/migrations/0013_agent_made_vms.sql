-- SPDX-License-Identifier: Apache-2.0
-- Schema v13 (ADR-0043): whether an agent made a VM. Cleared as soon as
-- somebody sets a password in it. VMs from before count as the user's.

ALTER TABLE vms ADD COLUMN agent_made INTEGER NOT NULL DEFAULT 0 CHECK (agent_made IN (0, 1));
