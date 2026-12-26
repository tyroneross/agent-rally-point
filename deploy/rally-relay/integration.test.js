// SPDX-License-Identifier: Apache-2.0
import assert from "node:assert/strict";
import {randomBytes,createHash} from "node:crypto";
import {execFile,spawn} from "node:child_process";
import {promisify} from "node:util";
import {mkdtemp,rm} from "node:fs/promises";
import {tmpdir} from "node:os";
import {join} from "node:path";
import test from "node:test";
import {once} from "node:events";
import {createServer} from "node:net";
import {writeFile} from "node:fs/promises";

test("offline handoff, competing clients, durable restart and unattended execution", async t => {
  const dir = await mkdtemp(join(tmpdir(),"rally-relay-"));
  const registry = {};
  const tokens = {};
  for (const id of ["mac-a","mac-b","cloud","outsider"]) {
    tokens[id] = randomBytes(32).toString("hex");
    registry[createHash("sha256").update(tokens[id]).digest("hex")] = {
      id,rooms:[id === "outsider" ? "other" : "org:project"],capabilities:[id === "cloud" ? "verify" : "handoff"]
    };
  }
  const vars = join(dir,".dev.vars");
  await writeFile(vars,"ENROLLMENTS='" + JSON.stringify(registry) + "'\n",{mode:0o600});
  const probe = createServer();
  probe.listen(0,"127.0.0.1"); await once(probe,"listening");
  const port = probe.address().port;
  await new Promise(resolve=>probe.close(resolve));
  const url = "http://127.0.0.1:"+port;
  async function start() {
    const child = spawn("node_modules/.bin/wrangler",["dev","--local","--ip","127.0.0.1","--port",String(port),
      "--persist-to",dir,"--env-file",vars],{stdio:["ignore","pipe","pipe"]});
    let log = "";
    child.stdout.on("data",b=>log+=b); child.stderr.on("data",b=>log+=b);
    const closed = once(child,"close");
    for (let i=0;i<150;i++) {
      if (child.exitCode !== null) throw Error(log);
      try { if ((await fetch(url)).status === 404) return {ready:url, dispose:async()=>{child.kill();await closed;}}; } catch {}
      await new Promise(resolve=>setTimeout(resolve,100));
    }
    child.kill(); await closed; throw Error(log);
  }
  let mf = await start();
  t.after(async () => { await mf.dispose(); await rm(dir,{recursive:true,force:true}); });
  const call = async (id,action,body={}) => fetch(new URL("/rooms/org:project/"+action,await mf.ready),{
    method:"POST",headers:{authorization:"Bearer "+tokens[id]},body:JSON.stringify(body)
  });
  const ok = async (...args) => {
    const res = await call(...args);
    const data = await res.json(); assert.equal(res.status,200,JSON.stringify(data)); return data;
  };
  const item = {id:"offline",target:"mac-b",text:"Review the selected changes"};
  assert.equal((await ok("mac-a","members")).find(m=>m.id==="mac-b").recently_seen,false);
  assert.equal((await ok("mac-a","send",item)).state,"queued");
  assert.equal((await call("outsider","status",{id:item.id})).status,403);
  assert.equal((await call("unknown","status",{id:item.id})).status,401);
  assert.equal(await ok("mac-a","claim"),null);
  await mf.dispose(); mf=await start();
  assert.equal((await ok("mac-b","claim")).envelope.event_id,item.id);
  assert.equal((await call("mac-a","ack",item)).status,403);
  assert.equal((await ok("mac-b","ack",item)).state,"acknowledged");
  assert.equal((await ok("mac-b","ack",item)).state,"acknowledged");
  const specific = {...item,id:"specific"};
  await ok("mac-a","send",specific);
  assert.equal((await call("mac-a","claim-id",specific)).status,404);
  assert.equal((await call("cloud","claim-id",specific)).status,403);
  assert.equal((await call("mac-b","claim-id",{id:"missing"})).status,404);
  assert.equal((await call("mac-b","claim-id",{id:""})).status,400);
  const claimed = await promisify(execFile)("python3",["client.py","claim","--id",specific.id],{
    env:{...process.env,RALLY_RELAY_URL:String(await mf.ready),RALLY_ROOM:"org:project",RALLY_RELAY_TOKEN:tokens["mac-b"]}
  });
  assert.equal(JSON.parse(claimed.stdout).envelope.event_id,specific.id);
  assert.equal((await ok("mac-b","claim-id",specific)).owner,"mac-b");
  assert.equal((await ok("mac-b","claim")).envelope.event_id,item.id);
  await ok("mac-b","ack",specific);
  await ok("mac-b","complete",{id:specific.id,result:"done"});
  assert.equal((await ok("mac-b","claim-id",specific)).state,"completed");
  assert.equal((await ok("mac-a","status",item)).state,"acknowledged");
  await ok("mac-b","complete",{id:item.id,result:"reviewed"});
  assert.equal((await ok("mac-a","send",item)).state,"completed");
  assert.equal((await call("mac-a","send",{...item,text:"different"})).status,409);
  await ok("mac-a","send",{...item,id:"race",target:"*"});
  assert.equal((await call("mac-b","claim-id",{id:"race"})).status,404);
  const claims = await Promise.all(["mac-a","mac-b"].map(id=>ok(id,"claim")));
  assert.equal(claims.filter(Boolean).length,1);
  assert.equal((await ok(claims.find(Boolean).owner,"claim")).envelope.event_id,"race");
  const watch = {peer:"mac-a",cursor:null};
  assert.equal((await call("outsider","watch",watch)).status,403);
  assert.equal((await call("unknown","watch",watch)).status,401);
  assert.equal((await call("mac-b","watch",{...watch,peer:"outsider"})).status,400);
  assert.deepEqual(await ok("mac-b","watch",watch),{cursor:""});
  const pending = ok("mac-b","watch",{...watch,cursor:""});
  await new Promise(resolve => setTimeout(resolve,150));
  const sealed = {id:"first",target:"mac-b",text:"opaque",capability:"sealed-v1"};
  await ok("cloud","send",{...sealed,id:"other-peer"});
  await ok("mac-a","send",{...sealed,id:"other-target",target:"cloud"});
  await ok("mac-a","send",sealed);
  assert.equal((await call("mac-b","claim-id",{id:sealed.id})).status,404);
  assert.deepEqual(await pending,{cursor:"first"});
  const second = ok("mac-b","watch",{...watch,cursor:"first"});
  await ok("mac-a","send",sealed);
  await ok("mac-a","send",{...sealed,id:"second"});
  assert.deepEqual(await second,{cursor:"second"});
  await mf.dispose(); mf=await start();
  assert.deepEqual(await ok("mac-b","watch",{...watch,cursor:"first"}),{cursor:"second"});
  assert.deepEqual(await ok("cloud","watch",watch),{cursor:"other-target"});
  const ids = ["second","missing","other-target"];
  assert.deepEqual(await ok("mac-b","statuses",{ids}),[await ok("mac-b","status",{id:"second"}),null,null]);
  assert.equal((await call("outsider","statuses",{ids})).status,403);
  for (const bad of [[],["a","b","c","d"],["x","x"],["bad /"],{}])
    assert.equal((await call("mac-b","statuses",{ids:bad})).status,400);
  const git = async (...args) => (await promisify(execFile)("git",["-C",dir,...args])).stdout.trim();
  await git("init","-q");
  await writeFile(join(dir,"work.txt"),"revision to verify\n");
  await git("add","work.txt");
  await git("-c","user.name=Relay Test","-c","user.email=test@example.invalid","-c","commit.gpgsign=false","commit","-qm","fixture");
  const revision = await git("rev-parse","HEAD");
  await ok("mac-a","send",{id:"night",text:revision,target:"*",capability:"verify"});
  assert.equal((await call("mac-a","claim",{capability:"verify"})).status,403);
  await promisify(execFile)("python3",["client.py","work","--capability","verify","--journal",join(dir,"worker.sqlite"),
    "--once","--","python3","verify_revision.py",dir],{
    env:{...process.env,RALLY_RELAY_URL:String(await mf.ready),RALLY_ROOM:"org:project",RALLY_RELAY_TOKEN:tokens.cloud}
  });
  const result = await ok("mac-a","status",{id:"night"});
  assert.equal(result.owner,"cloud");
  assert.deepEqual(JSON.parse(result.result),{exit:0,output:revision+"\n"});
});
