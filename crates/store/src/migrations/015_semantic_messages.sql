-- Keep transcript storage and FTS complete. Semantic search targets requests
-- and answers, not intermediate calls and tool dumps.
CREATE VIEW semantic_messages AS
SELECT * FROM messages
WHERE (role = 'user' OR (role = 'assistant' AND
       (tool_calls_json IS NULL OR json(tool_calls_json) = '[]')))
  AND trim(content, char(9,10,11,12,13,32)) <> '';

-- Hide legacy vectors before ranking, counting or checking readiness. A
-- rebuild can remove them physically without requiring an immediate re-embed.
CREATE VIEW searchable_embeddings AS
SELECT * FROM embeddings e
WHERE e.row_kind <> 'message' OR EXISTS (
    SELECT 1 FROM semantic_messages m WHERE m.id = CAST(e.row_id AS INTEGER)
);
