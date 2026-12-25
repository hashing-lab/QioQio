import {it,expect} from 'vitest';
import {renderToStaticMarkup} from 'react-dom/server';
import {MarkdownRenderer,markdownBodyText} from '../dom-widgets/MarkdownRenderer';
for (const [s,t] of [['# Head','Head'],['plain **bold** and `code`','plain bold and code'],['[Label](https://private.invalid)','Label'],['- One\n- Two','One\nTwo'],['> quote','quote'],['```ts\nconst x = 1\n```','const x = 1']]){
it(t,()=>{expect(markdownBodyText(s)).toBe(t);const d=document.createElement('div'); d.innerHTML=renderToStaticMarkup(<MarkdownRenderer markdown={s}/>);expect(d.textContent).toContain(t.replaceAll('\n',''));})
}
