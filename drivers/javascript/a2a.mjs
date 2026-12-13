// Narrow A2A v0.3.0 Task import. Authentication and task routing belong
// to the caller. A task may never select the principal or correction version.
export const A2A_VERSION = '0.3.0';

export async function reportTask(client, task, { id, contextId, key }) {
  if (!id || !contextId || task?.kind !== 'task' || task.id !== id ||
      task.contextId !== contextId || typeof contextId !== 'string') {
    throw new TypeError('Unexpected task or context');
  }
  switch (task.status?.state) {
    case 'submitted':
    case 'working':
    case 'auth-required':
    case 'input-required':
      return null;
    case 'failed':
    case 'rejected':
    case 'canceled':
      return client.request('report', { id, key, outcome: 'FAILED' });
    case 'completed': {
      const artifact = task.artifacts?.[0];
      const part = artifact?.parts?.[0];
      if (!Array.isArray(task.artifacts) || task.artifacts.length !== 1 ||
          typeof artifact?.artifactId !== 'string' || !artifact.artifactId ||
          !Array.isArray(artifact.parts) || artifact.parts.length !== 1 ||
          part?.kind !== 'data' || typeof part.data?.outcome !== 'string' ||
          Object.keys(part.data).length !== 1 || part.data.outcome === 'FAILED') {
        throw new TypeError('Expected one typed outcome artifact');
      }
      return client.request('report', { id, key, outcome: part.data.outcome });
    }
    default:
      throw new TypeError('Unsupported task state');
  }
}
