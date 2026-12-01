// The probe of Hydra cranks the house makes itself (instructions 90–92), run on the devnet TEE.
// It creates cranks and one `["probe"]` account, all sponsored by the house inside the rollup,
// and closes every one of them before it ends, also when a step fails. Rollup transactions are
// free; the run reports the house's balance before and after.
//
//   node scripts/probe.mjs            the whole run
//   node scripts/probe.mjs check      logs in, reads balances, asks the TEE which code it runs
//   node scripts/probe.mjs units      what each kind of fire costs in compute
//   node scripts/probe.mjs clean      closes whatever an earlier run left
//
// No dependencies: Node 22 or newer. Keys from KEYS_DIR (default ~/keys).
import { createHash, createPrivateKey, sign as edSign } from 'node:crypto'
import { readFileSync } from 'node:fs'
import { homedir } from 'node:os'

const TEE = process.env.TEE ?? 'https://devnet-tee.magicblock.app'
const KEYS = process.env.KEYS_DIR ?? `${homedir()}/keys`
const stage = process.argv[2] ?? 'run'

// ── bytes ──────────────────────────────────────────────────────────────────────────────────────
const ALPHABET = '123456789ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz'
function decode58(text) {
  let n = 0n
  for (const c of text) n = n * 58n + BigInt(ALPHABET.indexOf(c))
  const bytes = []
  for (; n > 0n; n >>= 8n) bytes.unshift(Number(n & 0xffn))
  for (const c of text) { if (c !== '1') break; bytes.unshift(0) }
  return Uint8Array.from(bytes)
}
function encode58(bytes) {
  let n = bytes.reduce((n, b) => (n << 8n) | BigInt(b), 0n)
  let text = ''
  for (; n > 0n; n /= 58n) text = ALPHABET[Number(n % 58n)] + text
  for (const b of bytes) { if (b !== 0) break; text = '1' + text }
  return text
}
const utf8 = s => new TextEncoder().encode(s)
const u64 = n => Uint8Array.from({ length: 8 }, (_, i) => Number((BigInt(n) >> BigInt(8 * i)) & 0xffn))
const readU64 = (bytes, at) => bytes.slice(at, at + 8).reduceRight((n, b) => (n << 8n) | BigInt(b), 0n)
const concat = parts => Uint8Array.from(parts.flatMap(p => [...p]))
const compact = n => n < 0x80 ? [n] : [(n & 0x7f) | 0x80, n >> 7]
const sha256 = parts => Uint8Array.from(createHash('sha256').update(concat(parts)).digest())
const same = (a, b) => a.length === b.length && a.every((x, i) => x === b[i])

const P = 2n ** 255n - 19n
const mod = n => ((n % P) + P) % P
const pow = (b, e) => { let r = 1n; for (b = mod(b); e > 0n; e >>= 1n, b = mod(b * b)) if (e & 1n) r = mod(r * b); return r }
const D = mod(-121665n * pow(121666n, P - 2n))
function onCurve(bytes) {
  const y = bytes.reduceRight((n, b) => (n << 8n) | BigInt(b), 0n) & ((1n << 255n) - 1n)
  if (y >= P) return false
  const u = mod(y * y - 1n), v = mod(D * y * y + 1n)
  const x = mod(u * pow(v, 3n) * pow(u * pow(v, 7n), (P - 5n) / 8n))
  const check = mod(v * x * x)
  return check === u || check === mod(-u)
}
function pda(seeds, program) {
  for (let bump = 255; bump >= 0; bump--) {
    const hash = sha256([...seeds, [bump], program, utf8('ProgramDerivedAddress')])
    if (!onCurve(hash)) return hash
  }
  throw new Error('no program address')
}

// ── the accounts ───────────────────────────────────────────────────────────────────────────────
const ROULETTE = decode58('roULPZup65qGoWNTNz3zinCeGei2mFg9Mvs3txXtPGn')
const HOUSE = decode58('6tUq481avL54kVnfujn1Zt6jV2sNijssda1tmomxQ8kY')
const HYDRA = decode58('eHyd5BU8QffvHi4GnXwxrK4WpS7pM2x9UGKHBWii7mf')
const MAGIC = decode58('Magic11111111111111111111111111111111111111')
const VAULT = decode58('MagicVau1t999999999999999999999999999999999')
const INSTRUCTIONS = decode58('Sysvar1nstructions1111111111111111111111111')
const PROBE = pda([utf8('probe')], ROULETTE)
const seedOf = id => sha256([ROULETTE, utf8('probe'), u64(id)])
const crankOf = id => pda([utf8('crank'), HOUSE, seedOf(id)], HYDRA)

// The devnet TEE makes 100 slots a second (measured), so a delay in slots is seconds times this.
const SLOTS = 100
const COUNT = 0, CLOSE = 1, REARM = 2
const IDS = [1, 2, 3, 4, 5, 6]

function keypair(file) {
  const bytes = Uint8Array.from(JSON.parse(readFileSync(`${KEYS}/${file}`, 'utf8')))
  const key = createPrivateKey({
    key: Buffer.concat([Buffer.from('302e020100300506032b657004220420', 'hex'), bytes.subarray(0, 32)]),
    format: 'der', type: 'pkcs8',
  })
  return { key, pubkey: bytes.subarray(32, 64), sign: message => Uint8Array.from(edSign(null, message, key)) }
}
const admin = keypair('devkDCABaxVfBw2MVzhU4FtnZeG48p7n2HadUeEKAr5.json')
const stranger = keypair('casino_stranger.json')

// ── the instructions ───────────────────────────────────────────────────────────────────────────
const meta = (pubkey, writable = false, signer = false) => ({ pubkey, writable, signer })

function fire(id, mode = COUNT, nextDelay = 0) {
  const accounts = [meta(PROBE, true), meta(INSTRUCTIONS)]
  if (mode !== COUNT) accounts.push(meta(HOUSE, true), meta(crankOf(id), true), meta(VAULT, true), meta(MAGIC), meta(HYDRA))
  return { program: ROULETTE, accounts, data: concat([u64(91), u64(id), [mode], u64(nextDelay)]) }
}
const trigger = (id, cranker) => ({
  program: HYDRA,
  accounts: [meta(crankOf(id), true), meta(cranker, true, true), meta(INSTRUCTIONS)],
  data: [1],
})
const adminAccounts = id => [
  meta(admin.pubkey, true, true), meta(HOUSE, true), meta(PROBE, true), meta(crankOf(id), true), meta(VAULT, true),
  meta(MAGIC), meta(HYDRA),
]
const schedule = ({ id, fireId = id, delay, interval = 1, fires = 1, mode = COUNT, nextDelay = 0 }) => ({
  program: ROULETTE,
  accounts: adminAccounts(id),
  data: concat([u64(90), u64(id), u64(fireId), u64(delay), u64(interval), u64(fires), [mode], u64(nextDelay)]),
})
const close = (id, dropProbe = false) => ({
  program: ROULETTE,
  accounts: adminAccounts(id),
  data: concat([u64(92), u64(id), [dropProbe ? 1 : 0]]),
})

/// A signed legacy transaction: `payer` first, then the other signers, writable before read-only.
function transaction(instructions, payer, blockhash) {
  const keys = [{ pubkey: payer.pubkey, writable: true, signer: true }]
  const add = m => {
    const known = keys.find(k => same(k.pubkey, m.pubkey))
    if (!known) return keys.push({ ...m })
    known.writable ||= m.writable
    known.signer ||= m.signer
  }
  for (const ix of instructions) {
    ix.accounts.forEach(add)
    add(meta(ix.program))
  }
  const rank = k => (k.signer ? 0 : 2) + (k.writable ? 0 : 1)
  const ordered = [keys[0], ...keys.slice(1).sort((a, b) => rank(a) - rank(b))]
  const index = pubkey => ordered.findIndex(k => same(k.pubkey, pubkey))
  const count = test => ordered.filter(test).length
  const message = concat([
    [count(k => k.signer), count(k => k.signer && !k.writable), count(k => !k.signer && !k.writable)],
    compact(ordered.length), ...ordered.map(k => k.pubkey), blockhash,
    compact(instructions.length),
    ...instructions.flatMap(ix => [
      [index(ix.program)], compact(ix.accounts.length), ix.accounts.map(a => index(a.pubkey)),
      compact(ix.data.length), ix.data,
    ]),
  ])
  if (count(k => k.signer) !== 1) throw new Error('one signer only')
  const signature = payer.sign(message)
  return { wire: Buffer.from(concat([[1], signature, message])).toString('base64'), signature: encode58(signature) }
}

// ── the rollup ─────────────────────────────────────────────────────────────────────────────────
const sleep = ms => new Promise(done => setTimeout(done, ms))

async function login(wallet) {
  const pubkey = encode58(wallet.pubkey)
  const { challenge } = await (await fetch(`${TEE}/auth/challenge?pubkey=${pubkey}`)).json()
  if (!challenge) throw new Error('the TEE gave no challenge')
  const reply = await fetch(`${TEE}/auth/login`, {
    method: 'POST',
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify({ pubkey, challenge, signature: encode58(wallet.sign(utf8(challenge))) }),
  })
  const { token } = await reply.json()
  if (!token) throw new Error(`the TEE refused the login (${reply.status})`)
  return token
}

async function call(url, method, params) {
  const reply = await fetch(url, {
    method: 'POST',
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify({ jsonrpc: '2.0', id: 1, method, params }),
  })
  const text = await reply.text()
  let json
  try { json = JSON.parse(text) } catch { throw new Error(`${method}: ${reply.status} ${text.slice(0, 200)}`) }
  if (json.error) throw new Error(`${method}: ${JSON.stringify(json.error)}`)
  return json.result
}

const rpc = {}
const as = wallet => rpc[encode58(wallet.pubkey)]
const blockhash = async url => decode58((await call(url, 'getLatestBlockhash', [{ commitment: 'confirmed' }])).value.blockhash)
const slot = () => call(as(admin), 'getSlot', [{ commitment: 'processed' }])
const balance = async key => (await call(as(admin), 'getBalance', [encode58(key), { commitment: 'processed' }])).value
async function account(key, url = as(admin)) {
  const { value } = await call(url, 'getAccountInfo', [encode58(key), { encoding: 'base64', commitment: 'processed' }])
  return value && { owner: value.owner, lamports: value.lamports, data: Uint8Array.from(Buffer.from(value.data[0], 'base64')) }
}
const fires = async () => {
  const probe = await account(PROBE)
  return probe?.data.length >= 24 ? { fires: readU64(probe.data, 0), slot: readU64(probe.data, 8), id: readU64(probe.data, 16) } : null
}
async function crank(id) {
  const found = await account(crankOf(id))
  if (!found || found.data.length < 120) return null
  return {
    owner: found.owner, size: found.data.length, authority: encode58(found.data.slice(0, 32)),
    next: readU64(found.data, 64), remaining: readU64(found.data, 80), executed: readU64(found.data, 96),
  }
}

const units = logs => (logs ?? []).filter(l => l.includes('consumed')).map(l => l.replace('Program ', '').replace(' compute units', ''))

/// What the transaction would do, without sending it: the error, the units and the logs.
async function simulate(instructions, payer) {
  const url = as(payer)
  const { wire } = transaction(instructions, payer, await blockhash(url))
  const { value } = await call(url, 'simulateTransaction', [wire, { encoding: 'base64', sigVerify: true, commitment: 'processed' }])
  return { err: value.err, units: value.unitsConsumed, logs: value.logs ?? [] }
}

/// Sends once and waits for the rollup to say what happened. Never sent twice.
async function send(instructions, payer) {
  const url = as(payer)
  const { wire, signature } = transaction(instructions, payer, await blockhash(url))
  await call(url, 'sendTransaction', [wire, { encoding: 'base64', skipPreflight: true }])
  for (let i = 0; i < 60; i++) {
    const status = (await call(url, 'getSignatureStatuses', [[signature]])).value[0]
    if (status) return { signature, err: status.err, slot: status.slot }
    await sleep(250)
  }
  throw new Error(`${signature} was not confirmed in time`)
}

/// Waits, on a subscription to the probe's account, for its count of fires to reach `target`.
function watch(target, ms) {
  return new Promise(done => {
    const ws = new WebSocket(as(admin).replace('https://', 'wss://'))
    const finish = result => { clearTimeout(timer); ws.close(); done(result) }
    const timer = setTimeout(async () => finish(await fires()), ms)
    ws.onopen = async () => {
      ws.send(JSON.stringify({
        jsonrpc: '2.0', id: 1, method: 'accountSubscribe',
        params: [encode58(PROBE), { encoding: 'base64', commitment: 'processed' }],
      }))
      const now = await fires()
      if (now && now.fires >= target) finish(now)
    }
    ws.onmessage = event => {
      const data = JSON.parse(event.data).params?.result?.value?.data?.[0]
      if (!data) return
      const bytes = Uint8Array.from(Buffer.from(data, 'base64'))
      if (bytes.length >= 24 && readU64(bytes, 0) >= target) finish({ fires: readU64(bytes, 0), slot: readU64(bytes, 8), id: readU64(bytes, 16) })
    }
    ws.onerror = async () => finish(await fires())
  })
}

// ── the run ────────────────────────────────────────────────────────────────────────────────────
const rows = []
const row = (n, question, pass, detail) => {
  rows.push({ n, question, pass, detail })
  console.log(`\n[${n}] ${pass === null ? 'NO ANSWER' : pass ? 'PASS' : 'FAIL'}  ${question}\n     ${detail}`)
  if (pass === false) throw new Error(`row ${n} failed`)
}
const errorOf = err => JSON.stringify(err)

async function clean() {
  for (const id of IDS) {
    if (!(await account(crankOf(id)))) continue
    const done = await send([close(id)], admin)
    console.log(`closed the crank for ${id}: ${done.err ? errorOf(done.err) : 'ok'}`)
  }
  if (await account(PROBE)) {
    // The rollup refuses a transaction that names a missing account writable, and the close names
    // a crank: so one is made, far from due, and closed with the probe's account.
    const made = await send([schedule({ id: IDS[0], delay: 3600 * SLOTS })], admin)
    const done = made.err ? made : await send([close(IDS[0], true)], admin)
    console.log(`closed the probe's account: ${done.err ? errorOf(done.err) : 'ok'}`)
  }
}

async function run() {
  const count = async () => (await fires())?.fires ?? 0n

  // 1, 12, 4, 5, 2, 3, 10: a crank that only counts, due in fifteen seconds.
  const zero = await count()
  const before = await balance(HOUSE)
  const made = await simulate([schedule({ id: 1, delay: 15 * SLOTS })], admin)
  const sent = await send([schedule({ id: 1, delay: 15 * SLOTS })], admin)
  if (sent.err) row(1, 'The house sponsors and owns a crank', false, `${errorOf(sent.err)}\n${made.logs.join('\n')}`)
  const first = await crank(1)
  const rent = before - await balance(HOUSE)
  row(1, 'The house sponsors and owns a crank', first?.authority === encode58(HOUSE) && first.owner === encode58(HYDRA),
    `crank ${encode58(crankOf(1))}, ${first?.size} bytes, owner ${first?.owner}, authority ${first?.authority}; ` +
    `the house paid ${rent} lamports for it and the probe's account; create: ${made.units} units`)

  const open = await account(crankOf(1), TEE).catch(error => ({ refused: error.message }))
  row(12, 'Is our crank readable without a token?', null,
    open?.data ? `yes: ${open.data.length} bytes come back to an anonymous read` : `no: ${open?.refused ?? 'nothing came back'}`)

  const alone = await simulate([fire(1)], stranger)
  row(4, 'Our instruction sent alone is refused', alone.err !== null, `${errorOf(alone.err)}`)

  const early = await simulate([trigger(1, stranger.pubkey), fire(1)], stranger)
  const earlySent = await send([trigger(1, stranger.pubkey), fire(1)], stranger)
  row(5, 'Trigger plus our instruction is refused before the crank is due',
    earlySent.err !== null && await count() === zero,
    `simulated ${errorOf(early.err)}; sent ${errorOf(earlySent.err)} (Hydra's 1 is NotYetExecutable); fires counted ${await count()}`)

  const landed = await watch(zero + 1n, 60_000)
  row(2, "MagicBlock's cranker fires a crank it did not make, with no tip", landed?.fires === zero + 1n,
    `fires counted: ${landed?.fires}`)
  row(3, 'It fires at the slot asked for', landed.slot >= first.next,
    `asked for slot ${first.next}, fired in slot ${landed.slot}: ${landed.slot - first.next} slots late, at ${SLOTS} slots a second`)

  const spent = await crank(1)
  const closing = await simulate([close(1)], admin)
  const closed = await send([close(1)], admin)
  row(10, 'A crank that is not closed stays, and the house can close it afterwards',
    spent !== null && closed.err === null && await crank(1) === null,
    `left behind with ${spent?.remaining} fires remaining, ${spent?.executed} executed; closed: ${errorOf(closed.err)}; close: ${closing.units} units`)

  // 6: a crank at 2's address holding 3's fire, due at once. Its fire must be refused.
  const base = await count()
  const foreign = await send([schedule({ id: 2, fireId: 3, delay: 0 })], admin)
  if (foreign.err) row(6, "A crank that is not the fire's own is refused", false, errorOf(foreign.err))
  const forged = await simulate([trigger(2, stranger.pubkey), fire(3)], stranger)
  await sleep(5000)
  const after = await count()
  const still = await crank(2)
  await send([close(2)], admin)
  row(6, "A crank that is not the fire's own is refused", after === base && forged.err !== null,
    `a crank holding the fire of another, due at once: simulated ${errorOf(forged.err)}; fires counted ${base} -> ${after}; ` +
    `the crank had ${still?.executed ?? '?'} executed when closed`)

  // 7: a stranger triggers ours once it is due.
  const seven = await send([schedule({ id: 4, delay: 5 * SLOTS })], admin)
  if (seven.err) row(7, 'A stranger may trigger our crank once it is due', false, errorOf(seven.err))
  const due = (await crank(4)).next
  while (BigInt(await slot()) < due) await sleep(20)
  const theirs = await send([trigger(4, stranger.pubkey), fire(4)], stranger)
  const counted = await watch(base + 1n, 20_000)
  await send([close(4)], admin)
  row(7, 'A stranger may trigger our crank once it is due', theirs.err === null ? true : null,
    theirs.err === null
      ? `the stranger's trigger ran in slot ${theirs.slot} (due ${due}); fires counted ${counted?.fires}`
      : `the cranker got there first: the stranger's came back ${errorOf(theirs.err)}; fires counted ${counted?.fires}`)

  // 8: a fire that closes its own crank.
  const eightBefore = await balance(HOUSE)
  const eight = await send([schedule({ id: 5, delay: 3 * SLOTS, mode: CLOSE })], admin)
  if (eight.err) row(8, 'A fire closes its own crank and the rent comes back', false, errorOf(eight.err))
  const held = eightBefore - await balance(HOUSE)
  const eightLanded = await watch(base + 2n, 30_000)
  const eightAfter = await balance(HOUSE)
  row(8, 'A fire closes its own crank and the rent comes back',
    eightLanded?.fires === base + 2n && await crank(5) === null && eightAfter === eightBefore,
    `rent held ${held} lamports; fires counted ${eightLanded?.fires}; crank gone: ${await crank(5) === null}; ` +
    `house ${eightBefore} -> ${eightAfter}`)

  // 9: a fire that closes its crank and makes the next under the same seed.
  const nineBefore = await balance(HOUSE)
  const nine = await send([schedule({ id: 6, delay: 3 * SLOTS, mode: REARM, nextDelay: 3 * SLOTS })], admin)
  if (nine.err) row(9, 'A fire closes its crank and schedules the next under the same seed', false, errorOf(nine.err))
  const nineLanded = await watch(base + 4n, 40_000)
  const nineAfter = await balance(HOUSE)
  row(9, 'A fire closes its crank and schedules the next under the same seed',
    nineLanded?.fires === base + 4n && await crank(6) === null && nineAfter === nineBefore,
    `fires counted ${nineLanded?.fires} (two expected from this crank); crank gone: ${await crank(6) === null}; ` +
    `house ${nineBefore} -> ${nineAfter}`)
}

/// What each kind of fire costs, read from the rollup's log stream: the TEE serves no
/// `getTransaction`, so a fire's logs are only seen as they pass.
async function unitsOfFires() {
  const seen = []
  const ws = new WebSocket(as(admin).replace('https://', 'wss://'))
  await new Promise(done => { ws.onopen = done })
  ws.send(JSON.stringify({
    jsonrpc: '2.0', id: 1, method: 'logsSubscribe',
    params: [{ mentions: [encode58(ROULETTE)] }, { commitment: 'processed' }],
  }))
  ws.onmessage = event => {
    const value = JSON.parse(event.data).params?.result?.value
    if (value) seen.push(value)
  }
  await sleep(500)
  const zero = (await fires())?.fires ?? 0n
  for (const [id, mode] of [[4, COUNT], [5, CLOSE], [6, REARM]]) {
    const made = await send([schedule({ id, delay: 2 * SLOTS, mode, nextDelay: 2 * SLOTS })], admin)
    if (made.err) throw new Error(`scheduling ${id}: ${errorOf(made.err)}`)
  }
  const alone = await simulate([schedule({ id: 3, delay: 3600 * SLOTS })], admin)
  console.log(`\ncreating a crank, the probe's account already there: ${alone.units} units (${errorOf(alone.err)})`)
  await watch(zero + 4n, 30_000)
  await sleep(3000)
  ws.close()
  console.log(`\n[11] the log stream gave ${seen.length} transactions`)
  for (const value of seen) console.log(`  ${value.err ? errorOf(value.err) : 'ok'}\n    ${units(value.logs).join('\n    ')}`)
}

for (const wallet of [admin, stranger]) rpc[encode58(wallet.pubkey)] = `${TEE}/?token=${await login(wallet)}`
console.log(TEE, JSON.stringify(await call(as(admin), 'getVersion', [])))
console.log(`house ${encode58(HOUSE)}  probe ${encode58(PROBE)}  admin ${encode58(admin.pubkey)}  stranger ${encode58(stranger.pubkey)}`)
const start = await balance(HOUSE)
console.log(`the house holds ${start} lamports in the rollup; the probe's account ${(await account(PROBE)) ? 'exists' : 'does not exist'}`)

if (stage === 'check') {
  // The old code answers 91 as an instruction it does not have; the new code refuses a fire
  // that no crank sent.
  const probe = await simulate([fire(1)], admin)
  console.log(`ProbeFire, simulated: ${errorOf(probe.err)}\n${probe.logs.join('\n')}`)
} else {
  try {
    if (stage === 'run') await run()
    if (stage === 'units') await unitsOfFires()
  } catch (error) {
    console.log(`\nSTOPPED: ${error.message}`)
  } finally {
    await clean()
    const end = await balance(HOUSE)
    console.log(`\nthe house: ${start} -> ${end} lamports (${end - start})`)
    for (const id of IDS) if (await account(crankOf(id))) console.log(`LEFT BEHIND: the crank for ${id}, ${encode58(crankOf(id))}`)
    if (await account(PROBE)) console.log(`LEFT BEHIND: the probe's account, ${encode58(PROBE)}`)
  }
}
