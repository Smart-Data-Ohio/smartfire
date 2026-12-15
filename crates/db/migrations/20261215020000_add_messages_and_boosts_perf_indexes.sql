CREATE INDEX index_messages_on_created_at_and_id ON messages (created_at, id);
CREATE INDEX index_boosts_on_message_id_and_created_at ON boosts (message_id, created_at);
