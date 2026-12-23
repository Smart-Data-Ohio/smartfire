-- What an owner last chose for a personal agent. NULL: never chosen. Grants can't answer this,
-- because losing a room revokes them.
ALTER TABLE agents ADD COLUMN chosen_capabilities TEXT;
-- Every save by the owner left an audit record of the abilities sent. The old form sent no
-- abilities when no rooms were picked, so a save with neither was not a choice about abilities.
-- Without a record, a save revoked the grants before it, so the choice is what was still held
-- after the owner's newest grant, even if a lost room has revoked it since.
UPDATE agents SET chosen_capabilities = COALESCE(
  (
    SELECT (
      SELECT json_group_array(value) FROM (
        SELECT DISTINCT sent.value FROM json_each(saved.details, '$.capabilities') sent
        WHERE sent.value IN ('read_messages', 'post_messages', 'react', 'manage_threads')
        ORDER BY sent.value
      )
    )
    FROM audit_logs saved
    WHERE saved.target_type = 'Agent' AND saved.target_id = agents.id
      AND saved.action = 'agent.access.update' AND saved.actor_id = agents.owner_id
      AND CASE WHEN json_valid(saved.details) THEN
        json_array_length(saved.details, '$.room_ids') > 0
        OR json_array_length(saved.details, '$.capabilities') > 0
      END
    ORDER BY saved.id DESC LIMIT 1
  ),
  (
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
            AND NOT EXISTS (SELECT 1 FROM rooms WHERE rooms.id = newest.room_id AND rooms.type = 'Rooms::Direct')
        ))
      ORDER BY chosen.capability
    ) HAVING COUNT(*) > 0
  )
) WHERE kind = 'personal';
-- A grant revoked by hand withdrew that ability, unless the agent still holds it in another room.
-- Losing a room leaves no such record.
UPDATE agents SET chosen_capabilities = (
  SELECT json_group_array(value) FROM (
    SELECT kept.value FROM json_each(agents.chosen_capabilities) kept
    WHERE EXISTS (
        SELECT 1 FROM agent_grants held
        WHERE held.agent_id = agents.id AND held.capability = kept.value
          AND held.granted_by_id = agents.owner_id AND held.revoked_at IS NULL
      )
      OR NOT EXISTS (
        SELECT 1 FROM agent_grants withdrawn
        JOIN audit_logs revoked ON revoked.target_type = 'AgentGrant' AND revoked.target_id = withdrawn.id
          AND revoked.action = 'agent.grant.revoke'
        WHERE withdrawn.agent_id = agents.id AND withdrawn.capability = kept.value
          AND withdrawn.granted_by_id = agents.owner_id
          AND revoked.id > COALESCE((
            SELECT MAX(saved.id) FROM audit_logs saved
            WHERE saved.target_type = 'Agent' AND saved.target_id = agents.id
              AND saved.action = 'agent.access.update' AND saved.actor_id = agents.owner_id
              AND CASE WHEN json_valid(saved.details) THEN
                json_array_length(saved.details, '$.capabilities') > 0
              END
          ), 0)
      )
    ORDER BY kept.value
  )
) WHERE kind = 'personal' AND chosen_capabilities IS NOT NULL;
