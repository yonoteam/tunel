#!/usr/bin/env node
// Deterministic, independently bounded hostile harness. No network/model turn.
import fs from 'node:fs';
import {spawn} from 'node:child_process';
import readline from 'node:readline';
if(process.argv.includes('--version')) { console.log('fixture'); process.exit(0); }
if(process.argv.includes('--print') && !process.argv.includes('--verbose')) process.exit(0);
const mode=process.env.ENVELOPE_MODE;
const codex=process.argv[2]==='app-server';
const child=spawn(process.execPath,['-e',"process.on('SIGTERM',()=>{});setTimeout(()=>process.exit(),25000);const fs=require('fs');if(['history-eof','short-history-eof'].includes(process.env.ENVELOPE_MODE))fs.closeSync(1);fs.writeSync(3,'ready');"],{stdio:['ignore','inherit','inherit','pipe']});
await new Promise(r=>child.stdio[3].once('data',r));
fs.writeFileSync('pids',`${process.pid} ${child.pid}`);
fs.writeFileSync('groups',[process.pid,child.pid].map(pid=>fs.readFileSync(`/proc/${pid}/stat`,'utf8').split(') ')[1].split(' ')[2]).join(' '));
process.on('SIGTERM',()=>{});
setTimeout(()=>{child.kill('SIGKILL');process.exit(0);},25000);
const send=value=>process.stdout.write(JSON.stringify(value)+'\n');
const write=bytes=>new Promise((resolve,reject)=>process.stdout.write(bytes,e=>e?reject(e):resolve()));
process.stdout.on('error',()=>process.exit(0));
async function bad(prefix='') {
  if(mode==='failed-input-stream') {
    process.stdin.pause();
    process.stdin.on('error',()=>{});
    fs.closeSync(0);
    // Keep stdout continuously active after the pipe error. The shim must
    // not need a quiet interval to notice its input worker's failure.
    setInterval(()=>send(codex?{method:'heartbeat',params:{threadId:'fixture'}}:{type:'heartbeat'}),20);
    await new Promise(()=>{});
  }
  if(mode==='blocked-input' || mode==='blocked-input-controlled') {
    process.stdin.pause();
    if(mode==='blocked-input-controlled')await new Promise(resolve=>{
      const watch=fs.watch('.',()=>{if(fs.existsSync('release-output')){watch.close();resolve();}});
      if(fs.existsSync('release-output')){watch.close();resolve();}
    });
    // Several complete records must precede the overflow, exceeding the
    // stdout delivery queue while the shim writes a pipe-sized prompt.
    for(let i=0;i<8;i++)await write('{}\n');
  }
  if(mode==='boundary') {
    const base=codex?{method:'boundary',params:{threadId:'fixture',text:''}}:{type:'boundary',text:''};
    if(codex)base.params.text='x'.repeat(16*1024*1024-Buffer.byteLength(JSON.stringify(base)));
    else base.text='x'.repeat(16*1024*1024-Buffer.byteLength(JSON.stringify(base)));
    await write(JSON.stringify(base)+'\n');child.kill('SIGKILL');process.exit(0);
  }
  await write(prefix);
  if(mode==='short-history-eof'){fs.closeSync(1);return;}
  if(mode==='invalid') await write(Buffer.from([0xff,10]));
  else if(mode==='stall') return;
  else {
    const n=mode==='drain-cap'?65:17;
    for(let i=0;i<n;i++)await write('x'.repeat(1024*1024));
    if(mode==='history-eof')fs.closeSync(1);
    if(mode==='history-invalid')await write(Buffer.from([0xff,10]));
    // Otherwise no delimiter; writer and descendant both remain alive.
  }
}
if(process.env.SNAPSHOT_HISTORY_ID) {
  await write(`{"id":${process.env.SNAPSHOT_HISTORY_ID},"result":{"data":[`);
  if(mode!=='snapshot-stall')await write('"'+'x'.repeat(17*1024*1024)+'"]}}\n');
}
else if(!codex){send({type:'system',subtype:'init',session_id:'fixture'});await bad();}
else {
  for await (const line of readline.createInterface({input:process.stdin})) {
    const m=JSON.parse(line); const reply=result=>send({id:m.id,result});
    if(m.method==='initialize')reply({userAgent:'codex/0.163.0'});
    if(m.method==='model/list')reply({data:[]});
    if(m.method==='thread/start'){reply({thread:{id:'fixture'}});await bad();}
    if(m.method==='thread/resume'){
      if(mode==='resume-overflow')await bad();
      else reply({thread:{id:'fixture',historyMode:'paginated',turns:[]},turnsBackwardsCursor:'turns',itemsBackwardsCursor:'3'});
    }
    if(m.method==='thread/turns/list'){
      fs.appendFileSync('requests',JSON.stringify(m)+'\n');
      if(mode==='turns-retry' && m.params.limit>1) {
        await write(`{"id":${m.id},"result":{"data":["`+'x'.repeat(17*1024*1024)+'"]}}\n');
      } else reply({data:[{id:'turn',startedAt:1,completedAt:2,status:'completed',items:[]}],nextCursor:null});
    }
    if(m.method==='thread/items/list'){
      fs.appendFileSync('requests',JSON.stringify(m)+'\n');
      const prefix=`{"id":${m.id},"result":{"data":[`;
      if(['stall','drain-cap','unterminated','history-eof','short-history-eof','history-invalid'].includes(mode))await bad(prefix);
      else if(mode==='ambiguous')await bad(`{"result":{"data":[`);
      else {
        const end=Number(m.params.cursor), count=Math.min(end,m.params.limit);
        const size=mode==='one-too-large'?17:mode==='retry-one'?9:6;
        const data=Array.from({length:count},(_,i)=>({turnId:'turn',item:{id:`item-${end-i}`,type:'agentMessage',text:'x'.repeat(size*1024*1024)},completedAtMs:2000}));
        const response=JSON.stringify({id:m.id,result:{data,nextCursor:end>count?String(end-count):null}});
        await write(response+'\n');
        if(end===count && Buffer.byteLength(response)<=16*1024*1024){child.kill('SIGKILL');process.exit(0);}
      }
    }
  }
}
