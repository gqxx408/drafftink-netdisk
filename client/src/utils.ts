export function formatSize(bytes: number | undefined | null): string {
  if (bytes === undefined || bytes === null) return "—";
  if (bytes < 1024) return `${bytes} B`;
  if (bytes < 1024 * 1024) return `${Math.round(bytes / 1024)} KB`;
  const mb = bytes / (1024 * 1024);
  if (mb < 1024) return `${mb.toFixed(1)} MB`;
  const gb = mb / 1024;
  if (gb < 1024) return `${gb.toFixed(gb < 10 ? 2 : 1)} GB`;
  return `${(gb / 1024).toFixed(2)} TB`;
}

export function formatTime(raw: string | undefined | null): string {
  if (!raw) return "—";
  const date = new Date(raw);
  if (Number.isNaN(date.getTime())) return raw;
  return new Intl.DateTimeFormat("zh-CN", {
    month: "2-digit",
    day: "2-digit",
    hour: "2-digit",
    minute: "2-digit",
    hour12: false,
  }).format(date);
}

export function iconForName(name: string, isDir = false): string {
  if (isDir) return "folder";
  const ext = name.split(".").pop()?.toLowerCase() ?? "";
  if (["png", "jpg", "jpeg", "gif", "webp", "svg"].includes(ext)) return "image";
  if (ext === "pdf") return "pdf";
  if (["xls", "xlsx", "ods", "csv"].includes(ext)) return "sheet";
  if (["ppt", "pptx", "odp"].includes(ext)) return "slides";
  if (["doc", "docx", "odt", "md", "txt"].includes(ext)) return "doc";
  return "file";
}

export function iconClassForName(name: string, isDir = false): string {
  if (isDir) return "folder";
  const ext = name.split(".").pop()?.toLowerCase() ?? "";
  if (["png", "jpg", "jpeg", "gif", "webp", "svg"].includes(ext)) return "img";
  if (ext === "pdf") return "pdf";
  if (["xls", "xlsx", "ods", "csv"].includes(ext)) return "ods";
  if (["ppt", "pptx", "odp"].includes(ext)) return "odp";
  if (["doc", "docx", "odt"].includes(ext)) return "odt";
  return "";
}

export function eventField(event: Record<string, unknown>, key: string): string {
  const value = event[key];
  if (typeof value === "string") return value;
  if (typeof value === "number") return String(value);
  return "—";
}

export function eventDetail(event: Record<string, unknown>): string {
  const payload = event.payload;
  if (payload && typeof payload === "object") {
    return JSON.stringify(payload)
      .replace(/[{}"]/g, "")
      .replace(/[,:]/g, " ")
      .slice(0, 120);
  }
  return "仅 ID / 哈希 / 版本";
}
