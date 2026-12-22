-- SPDX-License-Identifier: Apache-2.0
-- Schema v7 (ADR-0020, offline Linux template builds): how a template's
-- guest got the QEMU Guest Agent. 'pinned': offline, from the pinned package
-- on the build's seed volume; 'package_manager': from the distribution's
-- mirrors; 'none': no agent (Windows, and Linux templates built without
-- network access and without the pinned package). NULL until the template
-- is ready.

ALTER TABLE templates ADD COLUMN guest_agent TEXT
    CHECK (guest_agent IS NULL OR guest_agent IN ('pinned', 'package_manager', 'none'));

-- Before v7, Linux builds installed the agent with the guest's package
-- manager, and Windows builds installed none.
UPDATE templates
   SET guest_agent = CASE WHEN guest_os = 'linux' THEN 'package_manager' ELSE 'none' END
 WHERE state = 'ready';
