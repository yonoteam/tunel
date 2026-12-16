// A PDF built from readable source, shared by the walkthrough and device
// stories (a plain module: importing a test file would run its stories again).
//
// Every page is A4 unless `size` says otherwise (in PDF units), and draws
// only filled rectangles, no text, so nothing
// depends on fonts the sandboxed viewer may not fetch. Each page has a black
// square near its top left, so a drawn page has ink where a blank canvas has
// none, and a bar whose length grows with the page number, so two pages
// never draw the same picture. All bytes are ASCII, so string lengths are
// byte lengths and the cross-reference offsets are exact: a malformed
// fixture must never be what explains a blank viewer.

export const PDF_PAGE_WIDTH = 595;
export const PDF_PAGE_HEIGHT = 842;

export type PageSize = { readonly width: number; readonly height: number };
export const A4: PageSize = { width: PDF_PAGE_WIDTH, height: PDF_PAGE_HEIGHT };

export function pdfFixture(pages: number, label: string, size: PageSize = A4): string {
  const objects: string[] = [];
  // 1: catalog, 2: page tree, then a page and its content per page.
  const pageId = (i: number) => 3 + 2 * i;
  objects.push('<< /Type /Catalog /Pages 2 0 R >>');
  const kids = Array.from({ length: pages }, (_, i) => `${pageId(i)} 0 R`).join(' ');
  objects.push(`<< /Type /Pages /Kids [${kids}] /Count ${pages} >>`);
  for (let i = 0; i < pages; i += 1) {
    const bar = 20 + ((i * 13) % 500);
    const content = `0 0 0 rg\n40 ${size.height - 240} 200 200 re\nf\n`
      + `0.2 0.2 0.6 rg\n40 ${size.height - 300} ${bar} 30 re\nf\n`;
    objects.push(`<< /Type /Page /Parent 2 0 R /MediaBox [0 0 ${size.width} ${size.height}] `
      + `/Resources << >> /Contents ${pageId(i) + 1} 0 R >>`);
    objects.push(`<< /Length ${content.length} >>\nstream\n${content}endstream`);
  }
  let out = `%PDF-1.4\n% ${label}\n`;
  const offsets: number[] = [];
  objects.forEach((body, i) => {
    offsets.push(out.length);
    out += `${i + 1} 0 obj\n${body}\nendobj\n`;
  });
  const startxref = out.length;
  out += `xref\n0 ${objects.length + 1}\n0000000000 65535 f \n`;
  for (const off of offsets) out += `${String(off).padStart(10, '0')} 00000 n \n`;
  out += `trailer\n<< /Size ${objects.length + 1} /Root 1 0 R >>\nstartxref\n${startxref}\n%%EOF\n`;
  return out;
}
