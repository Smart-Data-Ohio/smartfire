CREATE INDEX index_agent_approvals_on_agent_id_and_id ON agent_approvals (agent_id, id);
CREATE INDEX index_agent_approvals_on_pending_expires_at ON agent_approvals (expires_at, id) WHERE status = 'pending';
CREATE INDEX index_agent_events_on_agent_id_event_type_and_id ON agent_events (agent_id, event_type, id);
