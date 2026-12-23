-- What an owner last chose for a personal agent. NULL: never chosen. Grants can't answer this,
-- because losing a room revokes them.
ALTER TABLE agents ADD COLUMN chosen_capabilities TEXT;
-- A save revokes the grants before it, so the owner's last choice is what was still held after
-- their newest grant, even if a lost room has revoked it since.
UPDATE agents SET chosen_capabilities = (
  SELECT json_group_array(capability) FROM (
    SELECT DISTINCT chosen.capability FROM agent_grants chosen
    WHERE chosen.agent_id = agents.id AND chosen.granted_by_id = agents.owner_id
      AND chosen.capability IN ('read_messages', 'post_messages', 'react', 'manage_threads')
      AND chosen.room_id IS NOT NULL
      AND NOT EXISTS (SELECT 1 FROM rooms WHERE rooms.id = chosen.room_id AND rooms.type = 'Rooms::Direct')
      AND (chosen.revoked_at IS NULL OR chosen.revoked_at > (
        SELECT MAX(newest.created_at) FROM agent_grants newest
        WHERE newest.agent_id = agents.id AND newest.granted_by_id = agents.owner_id
          AND newest.capability IN ('read_messages', 'post_messages', 'react', 'manage_threads')
          AND newest.room_id IS NOT NULL
      ))
    ORDER BY chosen.capability
  )
) WHERE kind = 'personal' AND EXISTS (SELECT 1 FROM agent_grants WHERE agent_id = agents.id);
-- Rooms saved with no abilities leave no grants, only this record.
UPDATE agents SET chosen_capabilities = '[]' WHERE kind = 'personal' AND EXISTS (
  SELECT 1 FROM audit_logs saved
  WHERE saved.id = (
      SELECT MAX(id) FROM audit_logs
      WHERE target_type = 'Agent' AND target_id = agents.id AND action = 'agent.access.update'
    )
    AND CASE WHEN json_valid(saved.details) THEN
      json_array_length(saved.details, '$.room_ids') > 0
      AND json_array_length(saved.details, '$.capabilities') = 0
    END
);
