export function size(bytes) {
  if (!bytes) return '';
  const units = ['B', 'KB', 'MB', 'GB'];
  let value = bytes;
  let unit = 0;
  while (value >= 1024 && unit < units.length - 1) { value /= 1024; unit += 1; }
  return `${value < 10 && unit > 0 ? value.toFixed(1) : Math.round(value)} ${units[unit]}`;
}

const rtf = new Intl.RelativeTimeFormat('en', { numeric: 'auto' });

/** "2 minutes ago", "yesterday", then a plain date for anything older than a week. */
export function ago(iso, now = Date.now()) {
  if (!iso) return '';
  const then = new Date(iso).getTime();
  if (Number.isNaN(then)) return '';

  const seconds = Math.round((then - now) / 1000);
  const abs = Math.abs(seconds);
  if (abs < 45) return 'just now';
  if (abs < 3600) return rtf.format(Math.round(seconds / 60), 'minute');
  if (abs < 86400) return rtf.format(Math.round(seconds / 3600), 'hour');
  if (abs < 7 * 86400) return rtf.format(Math.round(seconds / 86400), 'day');
  return new Date(then).toLocaleDateString('en-GB', { day: 'numeric', month: 'short', year: 'numeric' });
}

export function chapterRange(job) {
  return job.end ? `chapters ${job.start}\u2013${job.end}` : job.start > 1 ? `from chapter ${job.start}` : 'every chapter';
}

/** The comic's folder inside the library, taken from the first chapter file a job saved. */
export function jobFolder(job) {
  const first = (job.chapters || []).find((c) => c.file);
  return first && first.file.includes('/') ? first.file.slice(0, first.file.lastIndexOf('/')) : '';
}

/** Reads a pasted line as a comic link. Advisory only: the server decides in the end. */
export function parseLink(raw) {
  const text = raw.trim();
  if (!text) return null;

  let url;
  try { url = new URL(text); } catch { return { raw: text, ok: false, reason: 'That is not a link.' }; }

  const host = url.hostname.toLowerCase();
  const parts = url.pathname.split('/').filter(Boolean);
  const pretty = (slug) => slug.replace(/[-_]/g, ' ').replace(/^./, (c) => c.toUpperCase());

  if (/(^|\.)mangago\.(me|zone)$/.test(host)) {
    if (parts[0] !== 'read-manga' || !parts[1]) return { raw: text, ok: false, reason: 'Use the comic\u2019s page, the one with /read-manga/ in the address.' };
    return { raw: text, ok: true, key: `mangago:${parts[1]}`, name: pretty(parts[1]), label: 'Mangago' };
  }

  if (/(^|\.)mangadex\.org$/.test(host)) {
    const id = parts[0] === 'title' ? parts[1] : '';
    if (!/^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i.test(id || '')) return { raw: text, ok: false, reason: 'Use the comic\u2019s page, the one with /title/ in the address.' };
    return { raw: text, ok: true, key: `mangadex:${id.toLowerCase()}`, name: parts[2] ? pretty(parts[2]) : 'MangaDex comic', label: 'MangaDex' };
  }

  if (!/(^|\.)webtoons\.com$/i.test(host)) return { raw: text, ok: false, reason: 'Only webtoons.com, mangago.me and mangadex.org links work.' };
  if (/\/viewer/i.test(url.pathname)) return { raw: text, ok: false, reason: 'That is one episode. Use the comic\u2019s list page.' };

  const titleNo = url.searchParams.get('title_no');
  if (!titleNo || !/^\d+$/.test(titleNo)) return { raw: text, ok: false, reason: 'The link has no title_no. Open the comic\u2019s list page.' };

  const slug = parts.length >= 2 ? parts[parts.length - 2] : '';
  const name = slug ? slug.replace(/-/g, ' ').replace(/^./, (c) => c.toUpperCase()) : `Title ${titleNo}`;

  return { raw: text, ok: true, titleNo, name, key: `webtoons:${titleNo}`, label: `title ${titleNo}` };
}
