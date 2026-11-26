ALTER TABLE attempt_reservations ADD COLUMN usage_snapshot TEXT CHECK(json_valid(usage_snapshot));
-- Earlier versions kept the complete model/stage configuration in attempts.plan.
-- Historical names absent from that format fall back to immutable identifiers.
WITH profiles AS (
  SELECT a.id, a.pid, r.source, r.task_id, s.workflow_id, s.stage_id,
         json_extract(st.value,'$.stage.name') AS stage_name,
         json_extract(st.value,'$.connections['||r.profile_index||'].modelId') AS model
  FROM attempts a JOIN attempt_reservations r ON a.id=r.attempt_id
  JOIN stage_instances s ON s.id=a.instance_id JOIN json_each(a.plan,'$.stages') st
  WHERE r.source IN ('codex','kimi') AND json_extract(st.value,'$.stage.id')=s.stage_id
)
UPDATE attempt_reservations AS r SET usage_snapshot=json_object(
    'model',json_array(p.source,p.model),'modelName',p.source||' / '||p.model,
    'chat',p.task_id,'chatName',p.task_id,'workflow',p.workflow_id,'workflowName',p.workflow_id,
    'stage',p.stage_id,'stageName',p.stage_name)
FROM profiles p WHERE p.id=r.attempt_id AND p.model IS NOT NULL;
INSERT INTO usage_records(id,attempt_id,snapshot,input_tokens,output_tokens,cache_tokens)
SELECT a.id,a.id,r.usage_snapshot,CAST(json_extract(r.usage,'$.input') AS TEXT),
       CAST(json_extract(r.usage,'$.output') AS TEXT),CAST(json_extract(r.usage,'$.cache') AS TEXT)
FROM attempts a JOIN attempt_reservations r ON a.id=r.attempt_id
WHERE a.pid IS NOT NULL AND r.usage IS NOT NULL AND r.usage_snapshot IS NOT NULL
ON CONFLICT DO NOTHING;
CREATE INDEX usage_chat ON usage_records(json_extract(snapshot,'$.chat'));
INSERT INTO schema_migrations VALUES(12);
