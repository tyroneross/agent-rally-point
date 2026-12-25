// SPDX-License-Identifier: Apache-2.0
import { DurableObject } from "cloudflare:workers";

const identifier = value => typeof value === "string" && /^[a-zA-Z0-9][\w.:-]{0,127}$/.test(value);
const reply = (value, status = 200) => Response.json(value, {status, headers: {"Cache-Control":"no-store"}});
const error = (message, status) => reply({error: message}, status);

export default {
  async fetch(request, env) {
    const path = new URL(request.url).pathname;
    const match = /^\/rooms\/([\w.:-]+)\/(send|claim|claim-id|ack|complete|status|members|watch|statuses)$/.exec(path);
    if (!match || !identifier(match[1])) return error("unknown route", 404);
    if (request.method !== "POST") return error("POST required", 405);
    const token = /^Bearer ([A-Za-z0-9_-]{32,128})$/.exec(request.headers.get("Authorization") || "");
    if (!token) return error("invalid credential", 401);
    const digest = await crypto.subtle.digest("SHA-256", new TextEncoder().encode(token[1]));
    const key = Array.from(new Uint8Array(digest), b => b.toString(16).padStart(2,"0")).join("");
    const registry = JSON.parse(env.ENROLLMENTS || "{}");
    const member = registry[key];
    if (!member) return error("invalid credential", 401);
    const [ , room, action ] = match;
    const members = Object.values(registry).filter(m => m.rooms.includes(room));
    if (!member.rooms.includes(room)) return error("room access denied", 403);
    const length = request.headers.get("content-length");
    if (length === null || Number(length) > 32768) return error("bounded request body required", 413);
    let data;
    try { data = await request.json(); } catch { return error("invalid JSON", 400); }
    if (!data || typeof data !== "object" || Array.isArray(data)) return error("object required", 400);
    return env.ROOMS.getByName(room).apply(room, member, members.map(m => m.id), action, data);
  }
};

export class Room extends DurableObject {
  constructor(ctx, env) {
    super(ctx, env);
    this.waiters = new Set();
    this.sql = ctx.storage.sql;
    this.sql.exec(`CREATE TABLE IF NOT EXISTS items (
      id TEXT PRIMARY KEY, sender TEXT NOT NULL, target TEXT NOT NULL, capability TEXT NOT NULL,
      text TEXT NOT NULL, created REAL NOT NULL, owner TEXT, accepted INTEGER DEFAULT 0, result TEXT);
      CREATE INDEX IF NOT EXISTS addressed ON items(target,sender,capability);
      CREATE INDEX IF NOT EXISTS pending ON items(owner, target, capability);
      CREATE TABLE IF NOT EXISTS presence (id TEXT PRIMARY KEY, seen INTEGER NOT NULL)`);
  }

  apply(room, member, members, action, data) {
    const sql = this.sql;
    const actor = member.id;
    // Only hints for the authenticated recipient. Check and arm in one turn.
    if (action === "watch") {
      const {peer, cursor} = data;
      if (!identifier(peer) || !members.includes(peer) ||
          !(cursor === null || cursor === "" || identifier(cursor))) return error("invalid watch",400);
      const latest = sql.exec(`SELECT id FROM items WHERE target=? AND sender=? AND capability='sealed-v1'
        ORDER BY rowid DESC LIMIT 1`,actor,peer).toArray()[0]?.id ?? "";
      if (cursor !== latest) return reply({cursor:latest});
      if (this.waiters.size >= 256 ||
          [...this.waiters].filter(w => w.actor === actor).length >= 16) return error("busy",429);
      return new Promise(resolve => {
        const waiter = {actor,peer,finish: id => {
          clearTimeout(timer);
          this.waiters.delete(waiter);
          resolve(reply({cursor:id}));
        }};
        const timer = setTimeout(() => waiter.finish(latest), 12000);
        this.waiters.add(waiter);
      });
    }
    const now = Date.now();
    sql.exec("INSERT INTO presence VALUES (?,?) ON CONFLICT(id) DO UPDATE SET seen=excluded.seen", actor, now);
    if (action === "members") {
      const seen = new Map(sql.exec("SELECT * FROM presence").toArray().map(r => [r.id,r.seen]));
      return reply(members.map(id => ({id, last_seen: seen.get(id) ?? null, recently_seen: now - (seen.get(id) ?? 0) < 60000})));
    }
    if (action === "statuses") {
      const {ids} = data;
      if (!Array.isArray(ids) || ids.length < 1 || ids.length > 3 ||
          !ids.every(identifier) || new Set(ids).size !== ids.length) return error("invalid batch",400);
      // Preserve single-status visibility and ordering. No claims or writes.
      return reply(ids.map(key => {
        const row = sql.exec("SELECT rowid AS seq,* FROM items WHERE id=?",key).toArray()[0];
        return row && [row.sender,row.target,row.owner].includes(actor) ? this.view(room,row) : null;
      }));
    }
    const {id, target, capability = "handoff", text} = data;
    if (action !== "claim" && !identifier(id)) return error("valid event id required", 400);
    const lookup = key => sql.exec("SELECT rowid AS seq,* FROM items WHERE id=?", key).toArray()[0];
    if (action === "send") {
      if (!(target === "*" || members.includes(target)) || !identifier(capability) ||
          typeof text !== "string" || !text.trim() || text.length > 16000) return error("invalid handoff", 400);
      const old = lookup(id);
      if (old && (old.sender !== actor || old.target !== target || old.capability !== capability || old.text !== text))
        return error("event id already used", 409);
      sql.exec("INSERT OR IGNORE INTO items(id,sender,target,capability,text,created) VALUES(?,?,?,?,?,?)",
        id,actor,target,capability,text,now/1000);
      if (!old && capability === "sealed-v1") {
        for (const w of this.waiters) {
          if (w.actor === target && w.peer === actor) w.finish(id);
        }
      }
    }
    // Separate route so an older worker cannot silently claim a different item.
    if (action === "claim-id") {
      if (capability !== "handoff" || !member.capabilities.includes("handoff"))
        return error("capability denied",403);
      const item = lookup(id);
      if (!item || item.target !== actor || item.capability !== "handoff")
        return error("unknown item",404);
      if (item.owner !== null && item.owner !== actor) return error("already claimed",409);
      if (item.owner === null) sql.exec("UPDATE items SET owner=? WHERE id=? AND owner IS NULL",actor,id);
      return reply(this.view(room,lookup(id)));
    }
    if (action === "claim") {
      if (!identifier(capability) || !member.capabilities.includes(capability)) return error("capability denied", 403);
      // Return outstanding work first, including after a lost claim response.
      const next = sql.exec(`SELECT id FROM items WHERE owner=? AND result IS NULL AND capability=?
        ORDER BY rowid LIMIT 1`,actor,capability).toArray()[0] ||
        sql.exec(`SELECT id FROM items WHERE owner IS NULL AND capability=? AND target IN (?, '*')
          ORDER BY rowid LIMIT 1`,capability,actor).toArray()[0];
      if (!next) return reply(null);
      sql.exec("UPDATE items SET owner=? WHERE id=? AND owner IS NULL",actor,next.id);
      return reply(this.view(room,lookup(next.id)));
    }
    const row = lookup(id);
    if (!row || ![row.sender,row.target,row.owner].includes(actor)) return error("unknown item",404);
    if (action === "ack" || action === "complete") {
      if (row.owner !== actor) return error("claimer required",403);
      if (action === "ack") sql.exec("UPDATE items SET accepted=1 WHERE id=?",id);
      else {
        if (!row.accepted) return error("acknowledge first",409);
        if (typeof data.result !== "string" || !data.result.length || data.result.length > 16000) return error("invalid result",400);
        if (row.result !== null && row.result !== data.result) return error("result already recorded",409);
        sql.exec("UPDATE items SET result=? WHERE id=?",data.result,id);
      }
    }
    return reply(this.view(room,lookup(id)));
  }

  view(room,row) {
    return {state: row.result !== null ? "completed" : row.accepted ? "acknowledged" : row.owner ? "claimed" : "queued",
      owner:row.owner, capability:row.capability, result:row.result, envelope:{
        delivery_schema:"rally.delivery.v1", repository_id:room, event_id:row.id, seq:row.seq,
        from:row.sender, to:row.target, kind:"deliver", type:"addition", text:row.text, ts:row.created
      }};
  }
}
