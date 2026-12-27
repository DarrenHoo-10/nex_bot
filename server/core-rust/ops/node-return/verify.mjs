import { audit } from './audit.mjs';
import { openCopy } from './files.mjs';
import { validateRequest, measured, finish } from './report.mjs';
import { baseline } from './inspect.mjs';
import { validateSchema } from './schema.mjs';

export function verify({ctx,snapshot,records,log_issues={},test_only=false},progress=()=>{}) {
  validateRequest(ctx,'verify',snapshot,log_issues);
  validateSchema(snapshot,test_only);
  snapshot??={state:{},inventory:{},evidence:{},unavailable:['emergency']};
  const source=baseline(ctx,snapshot);
  const view=openCopy(ctx,'verify');
  let checks,actual;
  try {
    progress('checks');
    checks=audit(view.s,view.projection,ctx,snapshot,records,source);
    actual=measured(view.s);
  } finally {view.close();}
  progress('hash');
  return finish(ctx,'verify',checks,source.reset,actual,log_issues);
}
