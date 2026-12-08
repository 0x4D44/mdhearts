// Runs a wasm32-wasip1 build of mdhearts-cli under Node: node wasi-run.mjs CLI.wasm ARGS...
import { readFile } from 'node:fs/promises';
import { WASI } from 'node:wasi';
const wasi = new WASI({ version: 'preview1', args: ['mdhearts-cli', ...process.argv.slice(3)] });
const mod = await WebAssembly.compile(await readFile(process.argv[2]));
const inst = await WebAssembly.instantiate(mod, wasi.getImportObject());
wasi.start(inst);
