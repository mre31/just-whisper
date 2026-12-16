// Run with gjs -m scripts/test-markdown.js. Checks card Markdown parsing.
import Pango from 'gi://Pango';
import {highlightCode, isPath, markdownToPango, parseAnswer, renderMarkdown} from '../gnome-extension/markdown.js';

function check(condition, description) {
    if (!condition)
        throw new Error(description);
}

function valid(markup, description) {
    try {
        Pango.parse_markup(markup, -1, '\0');
    } catch (error) {
        throw new Error(`${description}: ${error.message}\n${markup}`);
    }
}

const answer = [
    'İşte bir örnek:',
    '',
    '```javascript',
    "import Clutter from 'gi://Clutter';",
    '',
    'const timeline = new Clutter.Timeline({',
    '    duration: 1000, // 1 saniye',
    '});',
    "if (a < b && c > 0) log(\"<b>tamam</b>\");",
    '```',
    '',
    'Sonra **çalıştır**.',
].join('\n');

const blocks = parseAnswer(answer);
check(blocks.length === 3, `Expected 3 blocks, got ${JSON.stringify(blocks)}`);
check(blocks[0].kind === 'text' && blocks[2].kind === 'text', 'Paragraphs around code');
const code = blocks[1];
check(code.kind === 'code' && code.lang === 'javascript' && !code.open, 'Closed JS block');
check(code.raw.startsWith("import Clutter") && code.raw.includes('\n\nconst timeline'),
    'Code keeps inner blank lines');
check(code.raw.includes('    duration'), 'Code keeps indentation');

const markup = highlightCode(code.raw, code.lang);
valid(markup, 'Highlighted JS');
check(markup.includes('foreground="#c7a6ff">import</span>'), 'Keyword colored');
check(markup.includes('// 1 saniye'), 'Comment kept');
check(markup.includes('&lt;b&gt;tamam&lt;/b&gt;') && !markup.includes('<b>tamam'),
    'Code is escaped');
check(markup.includes('&amp;&amp;'), 'Operators escaped');

// While streaming, an open fence is already a code block.
const streaming = parseAnswer('Örnek:\n\n```py\nprint("merhaba")  # selam\nx = 1');
check(streaming.length === 2 && streaming[1].kind === 'code' && streaming[1].open,
    'Open fence renders as code');
const py = highlightCode(streaming[1].raw, 'py');
valid(py, 'Highlighted Python');
check(py.includes('style="italic"># selam</span>'), 'Python comment colored');

// Fences inside a paragraph count only at the start of a line.
check(parseAnswer('`inline` ve ``` değil').every(b => b.kind === 'text'), 'Inline backticks stay text');
check(parseAnswer('```\nnaked\n```')[0].lang === '', 'Fence without a language');
valid(highlightCode('const s = `a\nb`; // <x>', 'js'), 'Multi-line template string');
valid(highlightCode('- eski\n+ yeni\n@@ -1 +1 @@', 'diff'), 'Diff');
valid(markdownToPango('**kalın** ve `kod` <etiket>'), 'Paragraph markup');

// Images stand on their own line.
const withImage = parseAnswer('Bir kedi:\n![Tekir kedi](https://example.com/k.jpg)\nKaynak aşağıda.');
check(withImage.length === 3 && withImage[1].kind === 'image' &&
    withImage[1].url === 'https://example.com/k.jpg' && withImage[1].alt === 'Tekir kedi',
    `Image block: ${JSON.stringify(withImage)}`);

// Clickable files, folders and web links.
const {markup: linked, links} = renderMarkdown(
    'Klasörü `/home/ayse/Masaüstü/Yeni Klasör` içinde oluşturdum, dosya /tmp/notlar.txt. ' +
    'Bkz. [Unsplash](https://unsplash.com/s/kedi) ve https://wikimedia.org/x. km/h ve /etc değil.');
valid(linked, 'Linked paragraph');
const targets = links.map(l => l.target);
check(JSON.stringify(targets) === JSON.stringify([
    '/home/ayse/Masaüstü/Yeni Klasör', 'https://unsplash.com/s/kedi',
    '/tmp/notlar.txt', 'https://wikimedia.org/x',
]), `Targets: ${JSON.stringify(targets)}`);
check(links.find(l => l.target.startsWith('https://unsplash')).text === 'Unsplash', 'Link label');
check(!isPath('/usr/bin/ls -la') && !isPath('/tmp/a; rm x') && isPath('~/Belgeler'), 'Path heuristics');
check(renderMarkdown('[x](javascript:alert(1))').links.length === 0, 'Only web and file targets');
// The card shows only image lines the app downloads: outside fences,
// web or local URLs, at most four distinct.
const many = parseAnswer('```md\n![a](https://e.com/0.png)\n```\n' +
    [1, 2, 3, 4, 5].map(i => `![r${i}](https://e.com/${i}.png)`).join('\n') +
    '\n![tekrar](https://e.com/1.png)\n![veri](data:image/png;base64,AAAA)');
const shownImages = many.filter(b => b.kind === 'image').map(b => b.url);
check(JSON.stringify(shownImages) === JSON.stringify(['https://e.com/1.png', 'https://e.com/2.png',
    'https://e.com/3.png', 'https://e.com/4.png', 'https://e.com/1.png']),
`Images shown: ${JSON.stringify(shownImages)}`);

// Each link keeps its own span, even when labels repeat.
const twice = renderMarkdown('**Bak:** [burada](https://one.example) & [burada](https://two.example), ' +
    'burada değil. `~/Belgeler` ve <b>');
const [, , plain] = Pango.parse_markup(twice.markup, -1, '\0');
check(twice.links.length === 3, `Repeated links: ${JSON.stringify(twice.links)}`);
for (const link of twice.links)
    check(plain.slice(link.start, link.end).trim() === link.text, `Span of ${link.target} in "${plain}"`);
const [one, two] = ['https://one.example', 'https://two.example']
    .map(target => twice.links.find(l => l.target === target));
check(one.start < two.start && plain.lastIndexOf('burada', plain.indexOf('değil')) > two.end - 1,
    'Second label opens its own target');
check(!twice.links.some(l => plain.indexOf('burada değil') >= l.start &&
    plain.indexOf('burada değil') < l.end), 'Unlinked repeat of a label stays plain');
// Inline code inside a link label renders as code and stays one link.
const coded = renderMarkdown('Bkz. [`foo()`](https://example.com/foo) ve [`a` ile `b`](https://e.com).');
valid(coded.markup, 'Code inside link labels');
check(!coded.markup.includes('\u0000'), `Unexpanded token: ${JSON.stringify(coded.markup)}`);
const [, , codedPlain] = Pango.parse_markup(coded.markup, -1, '\0');
const foo = coded.links.find(l => l.target === 'https://example.com/foo');
check(foo.text === 'foo()' && codedPlain.slice(foo.start, foo.end).includes('foo()'),
    `Code link span: ${JSON.stringify(foo)} in "${codedPlain}"`);
// An explicit link wins over a path written inside its label.
const owned = renderMarkdown('[`/tmp/file.txt`](https://example.com/doc)');
check(owned.links.length === 1 && owned.links[0].target === 'https://example.com/doc',
    `Owned label: ${JSON.stringify(owned.links)}`);
console.log('Markdown OK');
