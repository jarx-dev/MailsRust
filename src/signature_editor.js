// Runs inside the compose page. Preserve mail layout, but never import an
// entire document's styles, controls or scripts into the editor or a message.
const localPhotos = new Set();
const signatureTag = /^(A|B|I|U|S|STRONG|EM|STRIKE|SPAN|DIV|P|FONT|SMALL|SUP|SUB|BR|HR|IMG|TABLE|THEAD|TBODY|TFOOT|TR|TD|TH|COL|COLGROUP|UL|OL|LI|H[1-6]|BLOCKQUOTE|PRE|CODE|CENTER)$/i;
function signatureFragment(html, initial = false, clipboardPhoto = null) {
    const t = document.createElement('template');
    t.innerHTML = html;
    clean(t.content);
    t.content.querySelectorAll('title,base,form,input,button,textarea,select,svg,math,video,audio,source,template,noscript').forEach(n => n.remove());
    const singlePhoto = clipboardPhoto && t.content.querySelectorAll('img').length === 1;
    for (const el of t.content.querySelectorAll('*')) {
        if (!signatureTag.test(el.tagName)) {
            el.replaceWith(...el.childNodes);
            continue;
        }
        for (const a of [...el.attributes]) {
            if (/^(width|height|title|alt|align|valign|cellspacing|cellpadding|border|colspan|rowspan|color|bgcolor|size|face|dir|style)$/.test(a.name)) continue;
            if (el.tagName === 'A' && a.name === 'href') {
                if (/^(https?:|mailto:|tel:)/i.test(a.value.trim())) continue;
                if (/^(?:[\w-]+\.)+[a-z]{2,}(?:[/?#]|$)/i.test(a.value.trim())) {
                    a.value = 'https://' + a.value.trim();
                    continue;
                }
            }
            if (el.tagName === 'IMG' && a.name === 'src') {
                if (/^(https:\/\/|data:image\/(png|jpeg|gif|webp);base64,)/i.test(a.value)) continue;
                if (initial && /^file:\/\/\//i.test(a.value)) localPhotos.add(el.src);
                if (localPhotos.has(el.src)) continue;
            }
            el.removeAttribute(a.name);
        }
        if (el.tagName === 'IMG') {
            if (singlePhoto) el.src = clipboardPhoto;
            // The recipient won't have the editor's responsive image rule.
            if (!el.style.maxWidth) el.style.maxWidth = '100%';
            const w = Number(el.getAttribute('width')), h = Number(el.getAttribute('height'));
            if (w > 0 && h > 0 && !el.style.height && !el.style.width) {
                el.style.aspectRatio = w + ' / ' + h;
                el.style.height = 'auto';
            }
        }
        if (el.tagName === 'IMG' && !el.hasAttribute('src')) {
            el.alt ||= '⚠';
            el.width = el.height = 32;
            el.style.cssText = 'display:inline-block';
        }
        for (const key of [...el.style]) {
            if (!/^(font|text-|line-height|letter-spacing|white-space|color$|background-color$|border|padding|margin|width$|height$|max-width$|aspect-ratio$|vertical-align|display$|overflow|object-fit|list-style-type)/.test(key)
                || /url\s*\(|var\s*\(/i.test(el.style.getPropertyValue(key))) el.style.removeProperty(key);
        }
    }
    return t.content;
}

ed.replaceChildren(signatureFragment(initialSignature, true));
ed.contentEditable = editableSignature ? 'true' : 'false';
post({t:'html', html:'', text:''});
if (editableSignature) {
    const warning = document.createElement('span');
    warning.setAttribute('role', 'alert');
    warning.style.color = '#a01818';
    bar.append(warning);
    const insertPhoto = window.pzInsertImg;
    window.pzInsertImg = (src, width) => {
        if (/^file:\/\/\//i.test(src)) localPhotos.add(new URL(src).href);
        insertPhoto(src, width);
    };
    let loading = 0;
    ed.addEventListener('paste', event => {
        const cd = event.clipboardData;
        if (!cd) return;
        event.preventDefault();
        warning.textContent = '';
        saveSel();
        const plain = cd.getData('text/plain');
        let code = /<!(?:doctype|--)/i.test(plain);
        for (const [, tag] of plain.matchAll(/<([a-z]\w*)(?=[\s/>])/ig)) {
            if (signatureTag.test(tag) || /^(html|body|section)$/i.test(tag)) { code = true; break; }
        }
        const markup = code ? plain : cd.getData('text/html');
        const images = [...cd.files].filter(f => f.type.startsWith('image/'));
        if (!markup && images.length > 1) {
            warning.textContent = photoError;
            return;
        }
        const insertMarkup = photo => {
            const wrapper = document.createElement('div');
            wrapper.append(signatureFragment(markup, false, photo));
            if (wrapper.childNodes.length) document.execCommand('insertHTML', false, wrapper.innerHTML);
            saveSel();
        };
        if (markup && (images.length !== 1 || !/<img\b/i.test(markup))) return insertMarkup(null);
        if (!images.length) {
            document.execCommand('insertText', false, plain);
            return;
        }
        const reader = new FileReader();
        const target = saved?.cloneRange();
        loading++;
        reader.onloadend = () => {
            loading--;
            if (!reader.result) warning.textContent = photoError;
            if (!target || !ed.contains(target.commonAncestorContainer)) return;
            saved = target;
            if (markup) { restore(); insertMarkup(reader.result); }
            else if (reader.result) window.pzInsertImg(reader.result, 96);
        };
        reader.readAsDataURL(images[0]);
    });
    window.pzReadSignature = () => {
        if (loading) return null;
        select(null);
        const wrapper = document.createElement('div');
        wrapper.append(signatureFragment(noZw(ed.innerHTML)));
        document.body.inert = true;
        return wrapper.innerHTML;
    };
}
