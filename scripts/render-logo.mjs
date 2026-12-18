import { readFileSync, writeFileSync } from 'node:fs';
import { resolve } from 'node:path';
import { Resvg } from '@resvg/resvg-js';

const root = resolve(import.meta.dirname, '..');
const svgPath = resolve(root, 'assets/app-icon.svg');
const pngPath = resolve(root, 'assets/app-icon-1024.png');

const svg = readFileSync(svgPath, 'utf8');
const resvg = new Resvg(svg, {
  fitTo: { mode: 'width', value: 1024 },
});
const pngData = resvg.render().asPng();
writeFileSync(pngPath, pngData);
console.log(`Rendered ${pngPath} (${pngData.length} bytes)`);
