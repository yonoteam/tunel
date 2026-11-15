export function walkthroughCanRun(binariesBuilt: boolean, required: boolean): boolean {
  if (!binariesBuilt && required) {
    throw new Error('walkthrough debug binaries are required but missing; run cargo build --workspace first');
  }
  return binariesBuilt;
}
