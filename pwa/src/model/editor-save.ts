/** A save prepared from the editor's text: the text as saved, its hash, the
 * id that ties its parts together, and the parts in order. Data only, so the
 * model can hold one. `pwa/src/upload.ts` makes it. */
export interface PreparedSave {
  text: string;
  textSha256: string;
  uploadId: string;
  parts: readonly string[];
}
