// node tools/release/ipfs-pin.test.mjs: the SigV4 signer against AWS's published example, and the
// image-size readers against small generated headers. (The live upload needs credentials.)
import assert from 'node:assert/strict';
import { signV4, imageSize } from './ipfs-pin.mjs';

// AWS S3 docs, "Signature Calculations for the Authorization Header", Example: GET Object.
const empty = 'e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855';
const { signature, authorization } = signV4({
  method: 'GET',
  path: '/test.txt',
  headers: { host: 'examplebucket.s3.amazonaws.com', range: 'bytes=0-9', 'x-amz-content-sha256': empty, 'x-amz-date': '20130524T000000Z' },
  payloadHash: empty,
  key: 'AKIAIOSFODNN7EXAMPLE',
  secret: 'wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY',
  region: 'us-east-1',
});
assert.equal(signature, 'f0e8bdb87c964420e857bd35b5d6ed310bd44f0170aba48dd91039c6036bdb41');
assert.match(authorization, /SignedHeaders=host;range;x-amz-content-sha256;x-amz-date, /);

// PNG: signature + IHDR.
const png = Buffer.alloc(33);
Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]).copy(png);
png.writeUInt32BE(13, 8); png.write('IHDR', 12, 'ascii'); png.writeUInt32BE(1920, 16); png.writeUInt32BE(1080, 20);
assert.deepEqual(imageSize(png), { w: 1920, h: 1080 });

// JPEG: SOI, an APP0 segment, then SOF0 (height before width).
const jpg = Buffer.from([0xff, 0xd8, 0xff, 0xe0, 0x00, 0x04, 0x00, 0x00, 0xff, 0xc0, 0x00, 0x11, 0x08, 0x02, 0xd0, 0x05, 0x00, 0x03, 0, 0, 0, 0, 0, 0]);
assert.deepEqual(imageSize(jpg), { w: 1280, h: 720 });

// WebP: extended (VP8X), lossless (VP8L) and lossy (VP8 ) headers.
const webp = (kind, fill) => { const b = Buffer.alloc(40); b.write('RIFF', 0, 'ascii'); b.write('WEBP', 8, 'ascii'); b.write(kind, 12, 'ascii'); fill(b); return b; };
assert.deepEqual(imageSize(webp('VP8X', (b) => { b.writeUIntLE(2559, 24, 3); b.writeUIntLE(1439, 27, 3); })), { w: 2560, h: 1440 });
assert.deepEqual(imageSize(webp('VP8L', (b) => { b.writeUInt32LE((800 - 1) | ((600 - 1) << 14), 21); })), { w: 800, h: 600 });
assert.deepEqual(imageSize(webp('VP8 ', (b) => { b.writeUInt16LE(640, 26); b.writeUInt16LE(480, 28); })), { w: 640, h: 480 });

assert.equal(imageSize(Buffer.from('not an image at all, just text')), null);
console.log('ok');
