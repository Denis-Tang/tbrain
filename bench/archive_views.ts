// Test-only native tool fixture. Only the frozen, public case is readable; paths are enum keys.
import { readFileSync, appendFileSync, existsSync } from 'node:fs';
import { Type } from 'typebox';

const views = {
  '/all': 'All messages by relevance',
  '/by-role/user': 'User messages by relevance',
  '/by-role/assistant': 'Assistant messages by relevance',
  '/by-content/date': 'User messages with calendar dates by relevance',
  '/by-content/number': 'User messages with numbers by relevance',
  '/by-time/latest': 'Relevant user messages, ordered newest first',
};
const names = ['archive_all', 'archive_user', 'archive_assistant', 'archive_date', 'archive_number', 'archive_latest'];
const paths = Object.keys(views);
const state = process.env.VIEW_CASE!;
const arm = process.env.VIEW_ARM!;
export default function (pi: any) {
  const register = (name: string, description: string, key?: string) => pi.registerTool({
    name, label: name, description: 'Look up the current question. '+description,
    parameters: key ? Type.Object({}) : Type.Object({path: Type.Unsafe({type:'string',enum:paths})}),
    async execute(_id: string,args: any) {
      const item = JSON.parse(readFileSync(state,'utf8'));
      const path = key || args.path;
      const valid = key || paths.includes(path);
      const used = existsSync(item.trace);
      const text = used ? 'Lookup used. Answer now.' : valid ? item.results[path] : 'Unknown path.';
      appendFileSync(item.trace,JSON.stringify({name,path,used,length:text.length})+'\n');
      return {content:[{type:'text',text}],details:{}};
    }
  });
  if (arm==='B') register('read_archive',Object.entries(views).map(([p,label])=>p+': '+label).join('; '));
  else if (arm==='C') Object.entries(views).forEach(([p,label],i)=>register(names[i],label,p));
  else register('read_archive','All messages by relevance','/all');
}
