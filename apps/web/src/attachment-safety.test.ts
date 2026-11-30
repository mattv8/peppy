import { describe, expect, it } from "vitest";
import { inlineMediaType, safeSuggestedFilename } from "./attachment-safety";

describe("browser attachment safety", () => {
  it("allows only desktop-supported raster and media types inline", () => {
    ["image/jpeg", "image/png", "image/gif", "image/webp", "video/mp4", "video/3gpp", "audio/mpeg", "audio/amr"].forEach(mediaType => {
      expect(inlineMediaType(mediaType.toUpperCase())).toBe(mediaType);
    });
    expect(inlineMediaType("image/svg+xml")).toBeUndefined();
    expect(inlineMediaType("text/html")).toBeUndefined();
    expect(inlineMediaType("application/xml")).toBeUndefined();
    expect(inlineMediaType("text/javascript")).toBeUndefined();
  });

  it("uses a desktop-equivalent safe download name without removing emoji", () => {
    expect(safeSuggestedFilename("../invoice\u202efdp.exe")).toBe("..invoicefdp.exe");
    expect(safeSuggestedFilename("my.photo.jpg")).toBe("my.photo.jpg");
    expect(safeSuggestedFilename("notes.md")).toBe("notes.md");
    expect(safeSuggestedFilename("Meeting 10:30.txt")).toBe("Meeting 10:30.txt");
    expect(safeSuggestedFilename(`${"a".repeat(200)}.pdf`)).toBe(`${"a".repeat(124)}.pdf`);
    expect(safeSuggestedFilename("📎 report.txt")).toBe("📎 report.txt");
  });

  it("plays RCS voice notes and audio inline only for the allowlisted audio types", () => {
    ["audio/ogg", "audio/opus", "audio/aac", "audio/mp4", "audio/x-m4a", "audio/wav"].forEach(mediaType => {
      expect(inlineMediaType(mediaType)).toBe(mediaType);
    });
    expect(inlineMediaType("audio/flac")).toBeUndefined();
    expect(inlineMediaType("audio/x-ms-wma")).toBeUndefined();
    expect(inlineMediaType("application/ogg")).toBeUndefined();
  });
});
