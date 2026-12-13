// Run after signature_html_paste_data_image_and_preview exported edit.html to
// POCZTA_SIGNATURE_TEST_DIR. Requires playwright-core and a local Chrome.
const {chromium}=require('playwright-core')
;(async()=>{
 const browser=await chromium.launch({executablePath:process.env.CHROME || '/usr/bin/google-chrome',headless:true})
 try {
  const page=await browser.newPage()
  await page.goto(require('node:url').pathToFileURL(require('node:path').join(process.env.POCZTA_SIGNATURE_TEST_DIR,'edit.html')).href)
  const results=await page.evaluate(async ()=>{
   const ed=document.getElementById('pz-ed')
   const photo=ed.querySelector('img').src
   const paste=(s,type='text/html',node=ed,file=null)=>{
    ed.focus()
    const r=document.createRange()
    r.selectNodeContents(node)
    getSelection().removeAllRanges()
    getSelection().addRange(r)
    const cd=new DataTransfer()
    cd.setData(type,s)
    if(file)for(const item of [file].flat())cd.items.add(item)
    ed.dispatchEvent(new ClipboardEvent('paste',{clipboardData:cd,bubbles:true,cancelable:true}))
   }
   ed.innerHTML='<table><tr><td style="border-left:2px solid">Jan</td></tr></table>'
   paste('<b>Anna</b>','text/html',ed.querySelector('td').firstChild)
   const table=!!ed.querySelector('td b, td strong, td span') && ed.innerText.includes('Anna')
   const undo=document.execCommand('undo')&&ed.innerText.includes('Jan')
   paste('Anna<br><b>IT</b>','text/plain')
   const inline=!!ed.querySelector('br')
   paste('<!-- podpis --><b>Anna</b>','text/plain')
   const comment=ed.innerText.trim()==='Anna'
   paste('<!doctype html><title>X</title><b>Anna</b>','text/plain')
   const title=ed.innerText.trim()==='Anna'
   paste('<center>Anna</center>','text/plain')
   const center=ed.innerText.trim()==='Anna'
   paste('<a href="www.example.org">Anna</a>')
   const link=ed.querySelector('a')?.href==='https://www.example.org/'
   const files=['one','two'].map(name=>new File(['abc'],name+'.png',{type:'image/png'}))
   paste('','text/plain',ed,files)
   const multiple=!!document.querySelector('#pz-bar [role=alert]').textContent&&ed.innerText.trim()==='Anna'
   let file=true
   for(const src of ['blob:demo','https://example.org/blocked.png']){
    ed.replaceChildren()
    paste('<table><tr><td><img width="23" src="'+src+'"></td></tr></table>','text/html',ed,new File(['abc'],'photo.png',{type:'image/png'}))
    for(let i=0;i<50&&!ed.querySelector('td img');i++)await new Promise(r=>setTimeout(r,10))
    file &&= ed.querySelector('td img')?.src==='data:image/png;base64,YWJj'
   }
   paste('<img width="96" height="96" style="border-radius:50%" src="data:image/png;base64,AAAA">')
   const height=getComputedStyle(ed.querySelector('img')).height==='96px'
   paste('<img src="file:///not-allowed.png">')
   const placeholder=!ed.querySelector('img').hasAttribute('src')&&ed.querySelector('img').offsetWidth>=32
   window.pzInsertImg('file:///abc.png',96)
   paste('<table><tr><td><img src="file:///abc.png"></td></tr></table>')
   const frame=document.createElement('div')
   frame.style.cssText='width:130px;height:130px;overflow:hidden;border-radius:50%'
   frame.appendChild(new Image()).src=photo
   ed.append(frame)
   for(const style of ['width','both','inline']){
    const copy=frame.cloneNode(true)
    if(style==='inline')copy.firstChild.style.width='260px'
    else copy.firstChild.width=260
    if(style==='both')copy.firstChild.height=260
    ed.append(copy)
   }
   const saved=window.pzReadSignature()
   const moved=ed.querySelector('td img')?.src==='file:///abc.png'&&saved.split('file:///abc.png').length===2
   const recipient=document.createElement('iframe')
   document.body.append(recipient)
   recipient.contentDocument.body.innerHTML=saved
   const received=[...recipient.contentDocument.querySelectorAll('div img[src^="data:"]')]
   await Promise.all(received.map(img=>img.decode()))
   const scaled=received.length===4&&received.every(img=>img.width===130&&img.height===130)
   return {table,undo,inline,comment,title,center,link,multiple,file,height,placeholder,moved,scaled,frozen:document.body.inert}
  })
  console.log(results)
  if(!Object.values(results).every(Boolean))process.exitCode=1
 } finally {await browser.close()}
})()
