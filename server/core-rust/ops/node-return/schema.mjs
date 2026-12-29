// Closed sets for fields projected from PG. No free-form data goes to stderr.
const states={
  users:'active disabled deleted',workspaces:'active disabled deleted',memberships:'active revoked',
  external_identities:'active revoked',login_transactions:'pending consumed denied expired',
  device_credentials:'active rotated revoked',devices:'enrolling bound revoked',device_enrollments:'pending approved consumed denied expired',
  device_grants:'active revoked stale',device_local_grants:'active revoked',device_calls:'queued delivered running succeeded failed cancelled unknown',
  memory_forget_rules:'pending cleaning completed',model_connections:'active disabled revoked',bots:'active archived deleted',
  conversations:'open archived deleted',todos:'todo running review done',memory_documents:'active deleted',
  assistant_memories:'active retired deleted',workspace_memories:'active superseded deleted',kb_books:'active deleted',
  reviewed_memories:'active',
  cli_agent_ops:'sent succeeded failed unknown',cli_agent_requests:'pending answered resolved expired',
  cli_agent_accounts:'ok unauth missing conflict unknown',cli_team_dispatches:'starting running reported failed stopped unknown',
  cli_team_call_receipts:'in_progress done unknown',external_bot_pairing_codes:'pending paired expired',
  routine_occurrences:'pending running retrying succeeded failed cancelled skipped',
};
const phases={
  personal_wecom_messages:'processing completed failed',personal_wecom_outbound:'sending sent retry unknown',
  feishu_router_inbox:'pending routed ignored bound delivered failed',personal_feishu_messages:'pending retry routed ignored failed',
  feishu_delivery_parts:'pending sending sent cancelled needs_reconciliation failed',
};
const modes={agent_approval_settings:'standard full'};
const ciModes={personal_connector_monitors:'default_branch mine all off'};
const profiles={personal_feishu_apps:'pending publication unsupported error'};
const wakes={external_bots:'none active failed disabled'};
const connections={personal_feishu_apps:'idle connected busy disabled error',personal_wecom_apps:'idle connected disabled error'};

// New PG-only states must have a safe representation on the old reader.
// Leave the original evidence untouched for independent verification.
export const legacyStates={status:states,state:phases,mode:modes,ci_mode:ciModes,
  connection:connections,wake_status:wakes,profile_status:profiles};
const transitions=new Map([
  ['personal_wecom_outbound.state.closed','unknown'],
  ['personal_feishu_messages.state.parked','ignored'],
  ['feishu_delivery_parts.state.unknown','needs_reconciliation'],
  ['personal_feishu_apps.profile_status.sending','error'],
  ['personal_feishu_apps.profile_status.unknown','error']
]);
export function legacyValue(table,field,value) {
  return transitions.get(table+'.'+field+'.'+value)??value;
}

const checked=Object.entries(legacyStates);

export class SchemaError extends Error {
  constructor(table,field,value) {
    super('invalid export '+table+'.'+field+' '+String(value));
    this.issue={table,field,value};
  }
}
export function validateSchema(snapshot, testOnly) {
  if (!snapshot) return;
  if (snapshot.primary_ready && (!Array.isArray(snapshot.unavailable) || snapshot.unavailable.length)) {
    if (typeof RETURN_PRODUCTION!=='undefined' || !testOnly) throw new SchemaError('unavailable','domain',snapshot.unavailable);
  }
  for(const category of ['inventory','evidence','state']) for(const [table,rows] of Object.entries(snapshot[category])) {
    for(const row of rows) {
      for(const [field,sets] of checked) {
        if (!(field in row) || (field==='profile_status' && row[field]===null)) continue;
        if (typeof row[field]!=='string' || !sets[table]?.split(' ').includes(legacyValue(table,field,row[field])))
          throw new SchemaError(table,field,row[field]);
      }
    }
  }
}
