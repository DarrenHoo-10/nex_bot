import { audit } from './audit.mjs';
import { openCopy } from './files.mjs';
import { validateRequest, original, measured, finish } from './report.mjs';

export function verify({ctx,snapshot,records,log_issues={}},progress=()=>{}) {
  validateRequest(ctx,'verify',snapshot,log_issues);
  snapshot??={state:{},inventory:{},evidence:{},unavailable:['emergency']};
  const source=original(ctx,snapshot,records);
  const view=openCopy(ctx,'verify');
  let checks,actual;
  try {
    progress('checks');
    checks=audit(view.s,view.projection,ctx,snapshot,records,source);
    actual=measured(view.s);
  } finally {view.close();}
  progress('hash');
  return finish(ctx,'verify',checks,source.reset,actual);
}
