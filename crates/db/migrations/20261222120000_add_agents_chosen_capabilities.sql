-- What an owner last chose for a personal agent. NULL: never chosen. Grants can't answer this,
-- because losing a room revokes them.
ALTER TABLE agents ADD COLUMN chosen_capabilities TEXT;
UPDATE agents SET chosen_capabilities = (
  SELECT json_group_array(capability) FROM (
    SELECT DISTINCT chosen.capability FROM agent_grants chosen
    WHERE chosen.agent_id = agents.id
      AND chosen.capability IN ('read_messages', 'post_messages', 'react', 'manage_threads')
      AND (chosen.revoked_at IS NULL OR NOT EXISTS (
        SELECT 1 FROM agent_grants held WHERE held.agent_id = agents.id AND held.revoked_at IS NULL
      ))
    ORDER BY chosen.capability
  )
) WHERE kind = 'personal' AND EXISTS (SELECT 1 FROM agent_grants WHERE agent_id = agents.id);
