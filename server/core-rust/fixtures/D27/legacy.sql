-- Frozen origin/dev 27541a964. D27 source columns and keys without cross-domain constraints.
CREATE TABLE assistant_core_memory ("scope" TEXT, "bot_id" TEXT, "content" TEXT, "version" INTEGER, "updated_at" INTEGER, PRIMARY KEY(scope,bot_id));
CREATE TABLE assistant_memories ("id" TEXT, "bot_id" TEXT, "kind" TEXT, "title" TEXT, "content" TEXT, "refs_json" TEXT, "version" INTEGER, "status" TEXT, "created_at" INTEGER, "updated_at" INTEGER, "asserted_by" TEXT, "about" TEXT, "sensitivity" TEXT, PRIMARY KEY(id));
CREATE TABLE assistant_memory_imports ("id" TEXT, "bot_id" TEXT, "from_seq" INTEGER, "to_seq" INTEGER, "offset" INTEGER, PRIMARY KEY(id));
CREATE TABLE assistant_memory_migrations ("bot_id" TEXT, "name" TEXT, "state" TEXT, "snapshot_rowid" INTEGER, "triaged_rowid" INTEGER, "retired" INTEGER, "started_at" INTEGER, "completed_at" INTEGER, PRIMARY KEY(bot_id,name));
CREATE VIRTUAL TABLE assistant_memory_search USING fts5(memory_id UNINDEXED,body,tokenize='trigram');
CREATE TABLE assistant_memory_settings ("bot_id" TEXT, "enabled" INTEGER, "model" TEXT, "daily_budget" INTEGER, "cursor_seq" INTEGER, "cursor_offset" INTEGER, "version" INTEGER, "updated_at" INTEGER, "last_success" INTEGER, "last_error" TEXT, "next_attempt" INTEGER, "consolidated_at" INTEGER, "profile_at" INTEGER, "episode_cursor" INTEGER, PRIMARY KEY(bot_id));
CREATE TABLE assistant_memory_steps ("bot_id" TEXT, "step" TEXT, "failures" INTEGER, "next_at" INTEGER, "error" TEXT, "updated_at" INTEGER, PRIMARY KEY(bot_id,step));
CREATE TABLE assistant_memory_uses ("task_id" TEXT, "message_id" TEXT, PRIMARY KEY(task_id,message_id));
CREATE TABLE assistant_memory_versions ("id" TEXT, "version" INTEGER, "content" TEXT, "refs_json" TEXT, "created_at" INTEGER, PRIMARY KEY(id,version));
CREATE TABLE assistant_topic_evidence ("topic_id" TEXT, "memory_id" TEXT, "added_at" INTEGER, PRIMARY KEY(topic_id,memory_id));
CREATE TABLE assistant_topic_member_scan ("bot_id" TEXT, "kind" TEXT, "ref_id" TEXT, "scanned_at" INTEGER, PRIMARY KEY(bot_id,kind,ref_id));
CREATE TABLE assistant_topic_members ("topic_id" TEXT, "kind" TEXT, "ref_id" TEXT, "bot_id" TEXT, "placed_by" TEXT, "added_at" INTEGER, PRIMARY KEY(topic_id,kind,ref_id));
CREATE TABLE assistant_topic_moves ("id" TEXT, "bot_id" TEXT, "topic_id" TEXT, "action" TEXT, "before_json" TEXT, "after_json" TEXT, "actor" TEXT, "reverted_by" TEXT, "created_at" INTEGER, PRIMARY KEY(id));
CREATE TABLE assistant_topic_organize ("bot_id" TEXT, "checked_at" INTEGER, "rejected_json" TEXT, PRIMARY KEY(bot_id));
CREATE TABLE assistant_topic_state ("bot_id" TEXT, "core_patched_at" INTEGER, "facts_since_patch" INTEGER, PRIMARY KEY(bot_id));
CREATE TABLE assistant_topics ("topic_id" TEXT, "bot_id" TEXT, "summary" TEXT, "indexed_title" TEXT, "indexed_summary" TEXT, "indexed_at" INTEGER, "owner" TEXT, "role" TEXT, "parent_id" TEXT, "anchor" TEXT, "aliases_json" TEXT, "placed_by" TEXT, "split_from" TEXT, "overview_stale" INTEGER, "overview_at" INTEGER, "special" TEXT, "resident" INTEGER, "maintainer" TEXT, "resident_at" INTEGER, "sensitivity" TEXT, PRIMARY KEY(topic_id));
CREATE TABLE assistant_working_notes ("bot_id" TEXT, "content" TEXT, "task_id" TEXT, "version" INTEGER, "updated_at" INTEGER, PRIMARY KEY(bot_id));
CREATE TABLE cli_memory_state ("id" INTEGER, "covered_until" INTEGER, "covered_turn" TEXT, "failures" INTEGER, "next_at" INTEGER, PRIMARY KEY(id));
CREATE VIRTUAL TABLE conversation_episode_search USING fts5(episode_id UNINDEXED,body,tokenize='trigram');
CREATE TABLE conversation_episodes ("id" TEXT, "bot_id" TEXT, "conversation_id" TEXT, "first_entry" TEXT, "last_entry" TEXT, "started_at" INTEGER, "ended_at" INTEGER, "title" TEXT, "summary" TEXT, "open_items" TEXT, "refs_json" TEXT, "tokens" INTEGER, "created_at" INTEGER, "brief" TEXT, "detail_json" TEXT, PRIMARY KEY(id));
CREATE TABLE conversation_topic_marks ("conversation_id" TEXT, "input_seq" INTEGER, "created_at" INTEGER, PRIMARY KEY(conversation_id));
CREATE TABLE core_memory_receipts ("tool_call_id" TEXT, "scope" TEXT, "bot_id" TEXT, "expected_version" INTEGER, "committed_version" INTEGER, "result_json" TEXT, "committed_at" INTEGER, PRIMARY KEY(tool_call_id));
CREATE TABLE memory_alerts ("key" TEXT, "todo_id" TEXT, "raised_at" INTEGER, "cleared_at" INTEGER, PRIMARY KEY(key));
CREATE TABLE memory_content ("document_id" TEXT, "content" TEXT, PRIMARY KEY(document_id));
CREATE TABLE memory_document_versions ("document_id" TEXT, "version" INTEGER, "content" TEXT, "title" TEXT, "content_hash" TEXT, PRIMARY KEY(document_id,version));
CREATE TABLE memory_documents ("id" TEXT, "workspace_id" TEXT, "owner_user_id" TEXT, "scope" TEXT, "bot_id" TEXT, "title" TEXT, "storage_key" TEXT, "content_hash" TEXT, "source_json" TEXT, "status" TEXT, "created_at" INTEGER, "updated_at" INTEGER, "version" INTEGER, "book_id" TEXT, "page_slug" TEXT, "page_order" INTEGER, "summary" TEXT, "access_level" TEXT, PRIMARY KEY(id));
CREATE TABLE memory_forget_rules ("id" TEXT, "selector_hash" TEXT, "plan_json" TEXT, "status" TEXT, "created_at" INTEGER, "completed_at" INTEGER, PRIMARY KEY(id));
CREATE TABLE memory_forgotten_tasks ("task_id" TEXT, PRIMARY KEY(task_id));
CREATE TABLE memory_privacy_maintenance ("id" INTEGER, "active" INTEGER, PRIMARY KEY(id));
CREATE TABLE memory_retrieval_settings ("kind" TEXT, "enabled" INTEGER, "format" TEXT, "base_url" TEXT, "model" TEXT, "dimensions" INTEGER, "version" INTEGER, "updated_at" INTEGER, PRIMARY KEY(kind));
CREATE VIRTUAL TABLE memory_search USING fts5(document_id UNINDEXED,title,content,tokenize='trigram');
CREATE TABLE memory_task_dependencies ("task_id" TEXT, "parent_task_id" TEXT, PRIMARY KEY(task_id,parent_task_id));
CREATE TABLE memory_vectors ("kind" TEXT, "ref_id" TEXT, "model" TEXT, "dims" INTEGER, "vector" BLOB, "content_hash" TEXT, "updated_at" INTEGER, PRIMARY KEY(kind,ref_id));
CREATE TABLE memory_write_receipts ("tool_call_id" TEXT, "workspace_id" TEXT, "owner_user_id" TEXT, "bot_id" TEXT, "target_kind" TEXT, "memory_document_id" TEXT, "expected_version" INTEGER, "committed_version" INTEGER, "content_hash" TEXT, "storage_key" TEXT, "result_hash" TEXT, "committed_at" INTEGER, PRIMARY KEY(tool_call_id));
CREATE TABLE resident_shortened ("topic_id" TEXT, "bot_id" TEXT, "since" INTEGER, PRIMARY KEY(topic_id,bot_id));
CREATE TABLE task_recall ("task_id" TEXT, "bot_id" TEXT, "input_seq" INTEGER, "status" TEXT, "block" TEXT, "tokens" INTEGER, "refs_json" TEXT, "created_at" INTEGER, "topic_ids" TEXT, "hints_json" TEXT, PRIMARY KEY(task_id));
CREATE TABLE topic_delegations ("task_id" TEXT, "topic_id" TEXT, "target_bot_id" TEXT, "call_id" TEXT, "created_at" INTEGER, PRIMARY KEY(task_id,topic_id));
CREATE TABLE topic_pairs_judged ("a" TEXT, "b" TEXT, "verdict" TEXT, "judged_at" INTEGER, PRIMARY KEY(a,b));
CREATE TABLE user_topic_access ("topic_id" TEXT, "principal" TEXT, "role" TEXT, "granted_by_bot" TEXT, "task_id" TEXT, "quote" TEXT, "updated_at" INTEGER, PRIMARY KEY(topic_id,principal));
CREATE TABLE user_topic_indexed ("topic_id" TEXT, "bot_id" TEXT, "title" TEXT, "summary" TEXT, "indexed_at" INTEGER, PRIMARY KEY(topic_id,bot_id));
CREATE TABLE workspace_memories ("id" TEXT, "workspace_id" TEXT, "owner_user_id" TEXT, "scope" TEXT, "project_key" TEXT, "bot_id" TEXT, "kind" TEXT, "title" TEXT, "content" TEXT, "tags_json" TEXT, "source_kind" TEXT, "source_ref" TEXT, "sensitivity" TEXT, "status" TEXT, "superseded_by" TEXT, "version" INTEGER, "content_hash" TEXT, "created_at" INTEGER, "updated_at" INTEGER, PRIMARY KEY(id));
CREATE VIRTUAL TABLE workspace_memory_search USING fts5(
  memory_id UNINDEXED,
  project_key UNINDEXED,
  title,
  content,
  tags,
  tokenize='trigram'
);
CREATE TABLE workspace_memory_settings ("id" INTEGER, "enabled" INTEGER, "version" INTEGER, "model" TEXT, "fallback_model" TEXT, "model_connection_id" TEXT, "fallback_connection_id" TEXT, "organizer_bot_id" TEXT, PRIMARY KEY(id));
CREATE TABLE workspace_memory_versions ("memory_id" TEXT, "version" INTEGER, "title" TEXT, "content" TEXT, "tags_json" TEXT, "content_hash" TEXT, "actor" TEXT, "created_at" INTEGER, PRIMARY KEY(memory_id,version));
