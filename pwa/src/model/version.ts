export function versionLabel(version: string, released: boolean, buildId: string): string {
  return released ? `${version} · ${buildId}` : `${version}+${buildId}`;
}
