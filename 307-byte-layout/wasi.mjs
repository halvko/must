import { readFileSync } from 'node:fs';
import { WASI } from 'node:wasi';
process.removeAllListeners('warning');
const wasi = new WASI({ version: 'preview1' });
const { instance } = await WebAssembly.instantiate(readFileSync(process.argv[2]), { wasi_snapshot_preview1: wasi.wasiImport });
wasi.start(instance);
