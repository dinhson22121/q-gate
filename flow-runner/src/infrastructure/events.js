export function createEventWriter(stream) {
  return {
    emit(event) {
      stream.write(`${JSON.stringify(event)}\n`);
    },
  };
}

export async function readStdin(stream) {
  const chunks = [];
  for await (const chunk of stream) {
    chunks.push(chunk);
  }
  return Buffer.concat(chunks).toString('utf8');
}
