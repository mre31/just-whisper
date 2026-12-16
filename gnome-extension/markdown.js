// Markdown for the assistant card, rendered as Pango markup.
// Pure functions: no Shell imports, so plain gjs can test this module.

export function escapePango(text) {
    return String(text)
        .replace(/&/g, '&amp;')
        .replace(/</g, '&lt;')
        .replace(/>/g, '&gt;');
}

export function markdownToPango(raw) {
    return renderMarkdown(raw).markup;
}

/**
 * Renders a paragraph and lists the clickable spans in it as
 * `{text, target, start, end}`: web links, and file or folder paths.
 * `start` and `end` index the rendered text (markup without tags), so two
 * links with the same label each keep their own target.
 */
export function renderMarkdown(raw) {
    const links = [];
    const lines = String(raw || '').split('\n');
    const formatted = lines.map(line => {
        let work = line;
        let prefix = '';

        const heading = work.match(/^\s*#{1,3}\s+(.*)$/);
        if (heading)
            return `<span weight="semibold" foreground="#ffffff">${formatInline(heading[1], links)}</span>`;

        const bullet = work.match(/^\s*[-*•]\s+(.*)$/);
        if (bullet) {
            prefix = '<span foreground="#8ab4f8">•</span>  ';
            work = bullet[1];
        } else {
            const ordered = work.match(/^\s*(\d+\.)\s+(.*)$/);
            if (ordered) {
                prefix = `<span foreground="#8ab4f8" weight="semibold">${escapePango(ordered[1])}</span>  `;
                work = ordered[2];
            }
        }

        return prefix + formatInline(work, links);
    });
    return locateLinks(formatted.join('\n'), links);
}

// formatInline wraps each link as LINK_OPEN index LINK_MID markup LINK_CLOSE.
const LINK_OPEN = '\u0001';
const LINK_MID = '\u0002';
const LINK_CLOSE = '\u0003';

function locateLinks(marked, links) {
    let markup = '';
    let offset = 0;
    const open = [];
    for (let i = 0; i < marked.length;) {
        const char = marked[i];
        if (char === LINK_OPEN) {
            const mid = marked.indexOf(LINK_MID, i);
            open.push(links[Number(marked.slice(i + 1, mid))]);
            open.at(-1).start = offset;
            i = mid + 1;
        } else if (char === LINK_CLOSE) {
            open.pop().end = offset;
            i++;
        } else if (char === '<') {
            const close = marked.indexOf('>', i) + 1;
            markup += marked.slice(i, close);
            i = close;
        } else if (char === '&') {
            const close = marked.indexOf(';', i) + 1;
            markup += marked.slice(i, close);
            offset++;
            i = close;
        } else {
            markup += char;
            offset++;
            i++;
        }
    }
    return {markup, links: links.filter(link => !link.dropped)};
}

const LINK_COLOR = '#9ac6ff';

/** A local file or folder reference the user can open from the card. */
export function isPath(text) {
    const value = String(text).trim();
    return /^(~\/|\/|file:\/\/\/)[^\n\0]*$/.test(value) && value.length > 1 &&
        !/\s-{1,2}\w/.test(value) && !/[|;&$<>]/.test(value);
}

function isTarget(target) {
    return /^https?:\/\/\S+$/.test(target) || isPath(target);
}

function trimTrailing(text) {
    return text.replace(/[.,;:!?)\]]+$/, '');
}

function formatInline(text, links = []) {
    const tokens = [];
    // Source text of each token, so a link label can name what it shows.
    const sources = [];
    // The link each token registered, if any.
    const tokenLinks = [];
    const TOKEN = /\u0000T(\d+)\u0000/g;
    const source = text => text.replace(TOKEN, (_m, i) => sources[Number(i)] ?? '');
    const hold = (markup, link = null, raw = '') => {
        if (link) {
            links.push(link);
            markup = `${LINK_OPEN}${links.length - 1}${LINK_MID}${markup}${LINK_CLOSE}`;
        }
        tokens.push(markup);
        sources.push(raw);
        tokenLinks.push(link);
        return `\u0000T${tokens.length - 1}\u0000`;
    };

    let work = text.replace(/`([^`\n]+)`/g, (_m, code) => {
        if (isPath(code)) {
            return hold(`<span font_family="monospace" background="#1a202c" foreground="${LINK_COLOR}" underline="single"> ${escapePango(code)} </span>`,
                {text: code, target: code.trim()}, code);
        }
        return hold(`<span font_family="monospace" background="#1a202c" foreground="#bcd7ff"> ${escapePango(code)} </span>`,
            null, code);
    });

    work = work.replace(/\[([^\]]+)\]\(([^)\s]+)\)/g, (match, label, target) => {
        if (!isTarget(target))
            return match;
        // The label may hold inline code tokens. They expand below. An explicit
        // link owns its label: a path inside it is not a second link.
        for (const [, i] of label.matchAll(TOKEN)) {
            if (tokenLinks[Number(i)])
                tokenLinks[Number(i)].dropped = true;
        }
        return hold(`<span foreground="${LINK_COLOR}">${escapePango(label)}</span>`,
            {text: source(label), target}, source(label));
    });

    // Bare web addresses and absolute paths.
    work = work.replace(/(^|[\s(])(https?:\/\/[^\s<>\u0000]+|~?\/[^\s`<>()[\]"'*\u0000]+)/g,
        (match, lead, found) => {
            const target = trimTrailing(found);
            if (target.startsWith('/') && !target.slice(1).includes('/') && !/\.\w+$/.test(target))
                return match;
            if (!isTarget(target))
                return match;
            const rest = found.slice(target.length);
            return `${lead}${hold(`<span foreground="${LINK_COLOR}" underline="single">${escapePango(target)}</span>`,
                {text: target, target})}${rest}`;
        });

    work = escapePango(work);
    work = work.replace(/\*\*([^*\n]+)\*\*/g, '<b>$1</b>');
    work = work.replace(/(^|[^*])\*([^*\n]+)\*(?!\*)/g, '$1<i>$2</i>');

    // Tokens nest (inline code inside a link label), so expand until none
    // remain. Each pass resolves one level and tokens never contain themselves.
    for (let depth = 0; depth <= tokens.length && work.includes('\u0000T'); depth++)
        work = work.replace(TOKEN, (_m, i) => tokens[Number(i)] ?? '');
    return work;
}

const IMAGE_LINE = /^\s*!\[([^\]]*)\]\((\S+?)\)\s*$/;
// Matches the app's images::MAX_IMAGES and its URL rules, so every image
// block the card shows gets a download.
const MAX_IMAGES = 4;
const IMAGE_URL = /^(https?:\/\/|\/|~\/|file:\/\/\/)/;

const FENCE = /^\s*(`{3,}|~{3,})\s*([\w+#.-]*)/;

/**
 * Splits an answer into paragraphs, images and fenced code blocks:
 * `{kind: 'text', raw}`, `{kind: 'image', raw, alt, url}` or
 * `{kind: 'code', raw, lang, open}`. A fence still
 * open while the answer streams in becomes a code block right away.
 */
export function parseAnswer(answer) {
    const lines = String(answer || '').replace(/\r\n/g, '\n').split('\n');
    const blocks = [];
    const imageUrls = new Set();
    let text = [];
    const flushText = () => {
        for (const part of text.join('\n').split(/\n{2,}/)) {
            const raw = part.trim();
            if (raw)
                blocks.push({kind: 'text', raw});
        }
        text = [];
    };

    for (let i = 0; i < lines.length; i++) {
        const image = lines[i].match(IMAGE_LINE);
        const shown = image && IMAGE_URL.test(image[2]) &&
            (imageUrls.has(image[2]) || imageUrls.size < MAX_IMAGES);
        if (shown) {
            imageUrls.add(image[2]);
            flushText();
            blocks.push({kind: 'image', raw: lines[i].trim(), alt: image[1].trim(), url: image[2]});
            continue;
        }
        const fence = lines[i].match(FENCE);
        if (!fence) {
            text.push(lines[i]);
            continue;
        }
        flushText();
        const marker = fence[1];
        const code = [];
        let open = true;
        for (i++; i < lines.length; i++) {
            const close = lines[i].match(/^\s*(`{3,}|~{3,})\s*$/);
            if (close && close[1][0] === marker[0] && close[1].length >= marker.length) {
                open = false;
                break;
            }
            code.push(lines[i]);
        }
        // Keep indentation. Drop only blank edges of the block.
        while (code.length && !code[0].trim())
            code.shift();
        while (code.length && !code.at(-1).trim())
            code.pop();
        blocks.push({kind: 'code', raw: code.join('\n'), lang: fence[2].toLowerCase(), open});
    }
    flushText();
    return blocks;
}

const LANG_NAMES = {
    js: 'JavaScript', javascript: 'JavaScript', mjs: 'JavaScript', jsx: 'JSX',
    ts: 'TypeScript', typescript: 'TypeScript', tsx: 'TSX',
    py: 'Python', python: 'Python', rs: 'Rust', rust: 'Rust',
    sh: 'Shell', bash: 'Bash', zsh: 'Zsh', shell: 'Shell', console: 'Terminal',
    c: 'C', h: 'C', cpp: 'C++', 'c++': 'C++', cs: 'C#', csharp: 'C#',
    go: 'Go', java: 'Java', kotlin: 'Kotlin', kt: 'Kotlin', swift: 'Swift',
    rb: 'Ruby', ruby: 'Ruby', php: 'PHP', lua: 'Lua', sql: 'SQL',
    json: 'JSON', yaml: 'YAML', yml: 'YAML', toml: 'TOML', ini: 'INI',
    html: 'HTML', xml: 'XML', css: 'CSS', scss: 'SCSS', md: 'Markdown',
    markdown: 'Markdown', diff: 'Diff', dockerfile: 'Dockerfile', make: 'Makefile',
};

export function languageName(lang) {
    if (!lang)
        return 'Kod';
    return LANG_NAMES[lang] ?? lang;
}

const HASH_COMMENTS = new Set([
    'py', 'python', 'sh', 'bash', 'zsh', 'shell', 'console', 'rb', 'ruby',
    'yaml', 'yml', 'toml', 'ini', 'dockerfile', 'make', 'perl', 'r',
]);
const NO_HIGHLIGHT = new Set(['text', 'txt', 'plain', 'md', 'markdown']);

const KEYWORDS = new Set(`
    as async await break case catch class const continue def default del do elif
    else enum export extends false final finally fn for from func function if impl
    import in interface is lambda let loop match mod mut new nil none not null of
    or package pass pub private protected raise return self static struct super
    switch this throw true try type typeof undefined use var void where while with
    yield None True False echo then fi esac done local readonly sudo
`.split(/\s+/).filter(Boolean));

const COLORS = {
    keyword: '#c7a6ff',
    string: '#a8dba8',
    number: '#f5c18a',
    comment: '#7f8a99',
    deleted: '#ff9a9a',
    added: '#a8dba8',
};

function span(color, text, italic = false) {
    return `<span foreground="${color}"${italic ? ' style="italic"' : ''}>${escapePango(text)}</span>`;
}

/**
 * Light syntax coloring as Pango markup. It knows strings, comments, numbers
 * and common keywords, which is enough for short answers on a small card.
 */
export function highlightCode(code, lang = '') {
    const source = String(code).replace(/\t/g, '    ');
    if (NO_HIGHLIGHT.has(lang))
        return escapePango(source);
    if (lang === 'diff') {
        return source.split('\n').map(line => {
            if (/^[-<]/.test(line) && !line.startsWith('---'))
                return span(COLORS.deleted, line);
            if (/^[+>]/.test(line) && !line.startsWith('+++'))
                return span(COLORS.added, line);
            if (line.startsWith('@@'))
                return span(COLORS.comment, line);
            return escapePango(line);
        }).join('\n');
    }

    const hash = HASH_COMMENTS.has(lang);
    const slash = !hash || !lang;
    const parts = [];
    // Alternation order matters: comments and strings win over the rest.
    const token = new RegExp([
        slash ? String.raw`\/\*[\s\S]*?(?:\*\/|$)` : null,
        slash ? String.raw`\/\/[^\n]*` : null,
        hash || !lang ? String.raw`(?:^|(?<=\s))#[^\n]*` : null,
        String.raw`"(?:\\.|[^"\\\n])*"?`,
        String.raw`'(?:\\.|[^'\\\n])*'?`,
        String.raw`\`(?:\\.|[^\`\\])*\`?`,
        String.raw`\b\d[\d_]*(?:\.\d+)?\b`,
        String.raw`[A-Za-z_][\w]*`,
    ].filter(Boolean).join('|'), 'gm');
    let last = 0;
    for (const match of source.matchAll(token)) {
        const text = match[0];
        if (match.index > last)
            parts.push(escapePango(source.slice(last, match.index)));
        last = match.index + text.length;
        if (text.startsWith('/*') || text.startsWith('//') || text.startsWith('#'))
            parts.push(span(COLORS.comment, text, true));
        else if (/^["'`]/.test(text))
            parts.push(span(COLORS.string, text));
        else if (/^\d/.test(text))
            parts.push(span(COLORS.number, text));
        else if (KEYWORDS.has(text))
            parts.push(span(COLORS.keyword, text));
        else
            parts.push(escapePango(text));
    }
    parts.push(escapePango(source.slice(last)));
    return parts.join('');
}
