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
const DELEGATION = decode58('DELeGGvXpWV2fqJUhqcF5ZSYMS4JTLjteaAMARRSaeSh')
const VAULT_PROGRAM = decode58('VAULTrDSUBZ8AXL2kGVYE8eKAn7tgWXRPAevNGUsyTV')
const ledgerOf = wallet => pda([utf8('ledger'), wallet], VAULT_PROGRAM)
const recordOf = account => pda([utf8('delegation'), account], DELEGATION)
const noop = extra => ({ program: ROULETTE, accounts: extra, data: u64(0) })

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

for (const wallet of [admin, stranger]) rpc[encode58(wallet.pubkey)] = `${TEE}/?token=${await login(wallet)}`
console.log(TEE, JSON.stringify(await call(as(admin), 'getVersion', [])))
console.log(`house ${encode58(HOUSE)}  probe ${encode58(PROBE)}  admin ${encode58(admin.pubkey)}  stranger ${encode58(stranger.pubkey)}`)
const start = await balance(HOUSE)
console.log(`the house holds ${start} lamports in the rollup; the probe's account ${(await account(PROBE)) ? 'exists' : 'does not exist'}`)

const show = async (label, key, url = as(admin)) => {
  const found = await account(key, url).catch(error => ({ refused: error.message }))
  console.log(`  ${label} ${encode58(key)}: ` + (found?.data ? `owner ${found.owner}, ${found.lamports} lamports, ${found.data.length} bytes, authority@8 ${found.data.length >= 40 ? encode58(found.data.slice(8, 40)) : '-'}` : found?.refused ?? 'not there'))
}
if (stage === 'readonly') {
  const ghost = sha256([utf8('nobody-' + Date.now())])
  for (const writable of [false, true]) {
    const sim = await simulate([noop([meta(ghost, writable)])], admin)
    const sent = await send([noop([meta(ghost, writable)])], admin)
    console.log(`a no-op naming a missing account ${writable ? 'writable' : 'read-only'}: simulated ${JSON.stringify(sim.err)}, sent ${JSON.stringify(sent.err)}`)
  }
}
if (stage === 'records') {
  const BASE = 'https://rpc.magicblock.app/devnet'
  const who = { 'admin ledger': ledgerOf(admin.pubkey), 'house ledger': ledgerOf(HOUSE), 'stranger ledger': ledgerOf(stranger.pubkey) }
  for (const [label, key] of Object.entries(who)) {
    console.log(label)
    await show('on the rollup:        ', key)
    await show('on basenet:           ', key, BASE)
    await show('its record, rollup:   ', recordOf(key))
    await show('its record, basenet:  ', recordOf(key), BASE)
  }
}
const probe = (mode, { id = 0, delay = 0, ghost = new Uint8Array(32), data = 0, accounts = [] } = {}) => ({
  program: ROULETTE, accounts, data: concat([u64(90), [mode], u64(id), u64(delay), ghost, u64(data)]),
})
const adminAccounts = id => [meta(admin.pubkey, true, true), meta(HOUSE, true), meta(crankOf(id), true), meta(VAULT, true), meta(MAGIC), meta(HYDRA)]
if (stage === 'look') {
  const named = {
    'admin ledger': ledgerOf(admin.pubkey), "admin ledger's record": recordOf(ledgerOf(admin.pubkey)),
    "house ledger's record": recordOf(ledgerOf(HOUSE)), "stranger ledger's record": recordOf(ledgerOf(stranger.pubkey)),
  }
  const url = as(admin)
  console.log('as the program sees them:')
  for (const [label, key] of Object.entries(named)) {
    const { wire } = transaction([probe(0, { accounts: [meta(key)] })], admin, await blockhash(url))
    const reply = await call(url, 'simulateTransaction', [wire, { encoding: 'base64', sigVerify: true, commitment: 'processed' }]).catch(error => ({ refused: error.message }))
    if (reply.refused) { console.log(`  ${label}: ${reply.refused}`); continue }
    const at = Uint8Array.from(Buffer.from(reply.value.returnData?.data?.[0] ?? '', 'base64'))
    if (at.length < 76) { console.log(`  ${label}: nothing returned (${JSON.stringify(reply.value.err)})`); continue }
    const len = at[32] | (at[33] << 8) | (at[34] << 16)
    console.log(`  ${label}: owner ${encode58(at.slice(0, 32))}, ${len} bytes, authority@8 ${len >= 40 ? encode58(at.slice(44, 76)) : '-'}`)
  }
  const write = await simulate([{ program: ROULETTE, accounts: [meta(ledgerOf(admin.pubkey), true)], data: u64(0) }], admin)
  console.log(`a no-op naming the admin ledger writable: ${JSON.stringify(write.err)}`)
}
if (stage === 'stuck') {
  const ghost = sha256([utf8('nobody-' + Date.now())])
  const cases = { 1: { data: 255 }, 2: { data: 0, ghost } }
  const seen = { 1: [], 2: [] }
  const sockets = []
  for (const id of [1, 2]) {
    const ws = new WebSocket(as(admin).replace('https://', 'wss://'))
    await new Promise(done => { ws.onopen = done })
    ws.send(JSON.stringify({ jsonrpc: '2.0', id: 1, method: 'logsSubscribe', params: [{ mentions: [encode58(crankOf(id))] }, { commitment: 'processed' }] }))
    ws.onmessage = event => { const v = JSON.parse(event.data).params?.result; if (v) seen[id].push({ slot: v.context.slot, err: v.value.err }) }
    sockets.push(ws)
  }
  await sleep(500)
  try {
    for (const id of [1, 2]) {
      const made = await send([probe(1, { id, delay: 100, ...cases[id], accounts: adminAccounts(id) })], admin)
      console.log(`crank ${id} (${id === 1 ? 'its fire errors in the program' : 'its fire names a missing account writable'}): made ${JSON.stringify(made.err)}, due ${(await crank(id))?.next}`)
    }
    for (const wait of [15, 45]) {
      await sleep(wait * 1000)
      for (const id of [1, 2]) {
        const now = await crank(id)
        const slots = seen[id].map(s => s.slot)
        console.log(`after ${wait === 15 ? 15 : 60}s crank ${id}: ${now ? `still there, executed ${now.executed}, remaining ${now.remaining}` : 'gone'}; attempts seen in the log stream: ${seen[id].length}` +
          (slots.length ? `, slots ${slots.map(x => x - slots[0]).join(' ')} after the first; errors ${[...new Set(seen[id].map(s => JSON.stringify(s.err)))].join(' ')}` : ''))
      }
    }
  } finally {
    sockets.forEach(ws => ws.close())
    for (const id of [1, 2]) if (await account(crankOf(id))) console.log(`closed crank ${id}: ${JSON.stringify((await send([probe(2, { id, accounts: adminAccounts(id) })], admin)).err)}`)
    console.log(`the house: ${start} -> ${await balance(HOUSE)} lamports`)
  }
}
if (stage === 'version') {
  // The build that looks at a ledger's owner takes two accounts before the fire's own; the one
  // before it took four and answers NotEnoughAccountKeys.
  const dummy = [meta(HOUSE, true), meta(INSTRUCTIONS), meta(MAGIC), meta(INSTRUCTIONS), meta(INSTRUCTIONS), meta(VAULT), meta(MAGIC), meta(HYDRA)]
  const sim = await simulate([{ program: ROULETTE, accounts: dummy, data: concat([u64(40), [0]]) }], admin)
  console.log(`PayReferral's look with two accounts of its own: ${JSON.stringify(sim.err)}`)
}
