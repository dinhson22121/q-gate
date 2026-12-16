import { mkdir, writeFile } from 'node:fs/promises';
import { join } from 'node:path';

export async function createEvidenceWriter(outputDir) {
  await mkdir(outputDir, { recursive: true });
  return {
    writeJson: (name, value) => writeFile(join(outputDir, name), `${JSON.stringify(value, null, 2)}\n`),
  };
}
