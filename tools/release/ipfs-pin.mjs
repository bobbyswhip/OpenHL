// Pins screenshots to IPFS through a Filebase bucket and prints the CHANGELOG.md / guide line for
// each. Screenshots are never committed; pages reference them as ipfs://<cid> (site/README.md).
//
//   FILEBASE_KEY=... FILEBASE_SECRET=... FILEBASE_BUCKET=... node tools/release/ipfs-pin.mjs shot.webp ...
//
// No dependencies: a PUT to Filebase's S3-compatible API (https://s3.filebase.com), signed with AWS
// Signature Version 4. The credentials come from those environment variables only and are never
// printed. Files: .png, .jpg or .webp, at most 5 MB.
import crypto from 'node:crypto';
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const ENDPOINT = 'https://s3.filebase.com';
const REGION = 'us-east-1';
const MAX_BYTES = 5 * 1024 * 1024;
const TYPES = { '.png': 'image/png', '.jpg': 'image/jpeg', '.jpeg': 'image/jpeg', '.webp': 'image/webp' };

const sha256 = (data) => crypto.createHash('sha256').update(data).digest('hex');
const hmac = (key, data) => crypto.createHmac('sha256', key).update(data).digest();
// S3 path encoding: every byte but unreserved characters, '/' kept between segments.
const encodePath = (p) => p.split('/').map((s) => encodeURIComponent(s).replace(/[!'()*]/g, (c) => `%${c.charCodeAt(0).toString(16).toUpperCase()}`)).join('/');

// AWS Signature Version 4 for one request. `headers` must include host, x-amz-date and
// x-amz-content-sha256; returns the Authorization header value.
export function signV4({ method, path: p, query = '', headers, payloadHash, key, secret, region = REGION, service = 's3' }) {
  const amzDate = headers['x-amz-date'];
  const day = amzDate.slice(0, 8);
  const names = Object.keys(headers).map((h) => h.toLowerCase()).sort();
  const lower = Object.fromEntries(Object.entries(headers).map(([k, v]) => [k.toLowerCase(), String(v).trim().replace(/\s+/g, ' ')]));
  const canonical = [method, p, query, names.map((h) => `${h}:${lower[h]}\n`).join(''), names.join(';'), payloadHash].join('\n');
  const scope = `${day}/${region}/${service}/aws4_request`;
  const toSign = ['AWS4-HMAC-SHA256', amzDate, scope, sha256(canonical)].join('\n');
  const signingKey = hmac(hmac(hmac(hmac(`AWS4${secret}`, day), region), service), 'aws4_request');
  const signature = crypto.createHmac('sha256', signingKey).update(toSign).digest('hex');
  return { authorization: `AWS4-HMAC-SHA256 Credential=${key}/${scope}, SignedHeaders=${names.join(';')}, Signature=${signature}`, signature };
}

// Width and height from a PNG, JPEG or WebP header, or null.
export function imageSize(buf) {
  if (buf.length > 24 && buf.readUInt32BE(0) === 0x89504e47 && buf.toString('ascii', 12, 16) === 'IHDR') return { w: buf.readUInt32BE(16), h: buf.readUInt32BE(20) };
  if (buf.length > 4 && buf[0] === 0xff && buf[1] === 0xd8) {
    for (let i = 2; i + 9 < buf.length;) {
      if (buf[i] !== 0xff) return null;
      const marker = buf[i + 1], len = buf.readUInt16BE(i + 2);
      if (marker >= 0xc0 && marker <= 0xcf && ![0xc4, 0xc8, 0xcc].includes(marker)) return { w: buf.readUInt16BE(i + 7), h: buf.readUInt16BE(i + 5) };
      i += 2 + len;
    }
    return null;
  }
  if (buf.length > 30 && buf.toString('ascii', 0, 4) === 'RIFF' && buf.toString('ascii', 8, 12) === 'WEBP') {
    const kind = buf.toString('ascii', 12, 16);
    if (kind === 'VP8X') return { w: 1 + buf.readUIntLE(24, 3), h: 1 + buf.readUIntLE(27, 3) };
    if (kind === 'VP8 ') return { w: buf.readUInt16LE(26) & 0x3fff, h: buf.readUInt16LE(28) & 0x3fff };
    if (kind === 'VP8L') { const b = buf.readUInt32LE(21); return { w: 1 + (b & 0x3fff), h: 1 + ((b >> 14) & 0x3fff) }; }
  }
  return null;
}

async function pin(file, { key, secret, bucket }) {
  const ext = path.extname(file).toLowerCase();
  if (!TYPES[ext]) throw new Error(`${file}: only .png, .jpg and .webp`);
  const stat = fs.statSync(file);
  if (stat.size > MAX_BYTES) throw new Error(`${file}: ${(stat.size / 1048576).toFixed(1)} MB is over the 5 MB limit`);
  const body = fs.readFileSync(file);
  const name = path.basename(file);
  const url = new URL(`${ENDPOINT}/${encodePath(`${bucket}/${name}`)}`);
  const payloadHash = sha256(body);
  const headers = {
    host: url.host,
    'content-type': TYPES[ext],
    'x-amz-content-sha256': payloadHash,
    'x-amz-date': new Date().toISOString().replace(/[-:]/g, '').replace(/\.\d{3}/, ''),
  };
  const { authorization } = signV4({ method: 'PUT', path: url.pathname, headers, payloadHash, key, secret });
  const res = await fetch(url, { method: 'PUT', headers: { ...headers, authorization, 'content-length': String(body.length) }, body });
  if (!res.ok) throw new Error(`${file}: Filebase answered ${res.status} ${res.statusText}`);
  const cid = res.headers.get('x-amz-meta-cid');
  if (!cid) throw new Error(`${file}: uploaded, but Filebase sent no x-amz-meta-cid (is the bucket an IPFS bucket?)`);
  const size = imageSize(body);
  const alt = name.replace(/\.[^.]+$/, '').replace(/[-_]+/g, ' ');
  return `![${alt}](ipfs://${cid}${size ? ` "${size.w}x${size.h}"` : ''})`;
}

async function main(files) {
  const missing = ['FILEBASE_KEY', 'FILEBASE_SECRET', 'FILEBASE_BUCKET'].filter((k) => !process.env[k]);
  if (missing.length) {
    console.error(`ipfs-pin: set ${missing.join(', ')} in the environment (they are read from nowhere else).`);
    process.exit(2);
  }
  if (!files.length) {
    console.error('usage: node tools/release/ipfs-pin.mjs <file.png|.jpg|.webp>...');
    process.exit(2);
  }
  const creds = { key: process.env.FILEBASE_KEY, secret: process.env.FILEBASE_SECRET, bucket: process.env.FILEBASE_BUCKET };
  let failed = 0;
  for (const f of files) {
    try { console.log(await pin(f, creds)); } catch (e) { failed++; console.error(`ipfs-pin: ${e.message}`); }
  }
  console.error('Replace each alt text with what the picture shows before pasting.');
  process.exit(failed ? 1 : 0);
}

if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) main(process.argv.slice(2));
