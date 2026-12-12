const stage=document.querySelector('.stage'), motion=document.querySelector('#motion'), movie=document.querySelector('video'), copy=document.querySelector('#copy'), calm=matchMedia('(prefers-reduced-motion: reduce)');
const client=!!movie;
const reel=client?['Playground','Jump','Flight','Challenge','Vehicle test']:['Local deployment','Room connections','Save management'];
const times=client?[4200,1700,3400,3400,9800]:[3800,3800,3800];
const shots=[...document.querySelectorAll('.shot')];
const title=document.querySelector('.caption span'), chapters=document.querySelector('.chapters');
let paused=calm.matches, index=-1, position=0, previous=0;
const tabs=reel.map((name,i)=>{
 const btn=document.createElement('button');
 btn.ariaLabel='View '+name;
 btn.title=name;
 btn.innerHTML='<i></i>';
 btn.onclick=()=>{stage.classList.add('explored');show(i)};
 chapters.append(btn);
 return btn;
});
function show(i){
 index=i;position=0;
 title.textContent=(client?'Gameplay':'Server')+'  /  '+reel[i];
 stage.dataset.slide=i;
 tabs.forEach((t,j)=>{t.setAttribute('aria-pressed',String(i===j));t.firstChild.style.transform='scaleX('+(j<i?1:0)+')'});
 shots.forEach((el,j)=>{el.classList.toggle('visible',i===j);el.setAttribute('aria-hidden',String(j!==i))});
 if(movie){
   if(i===4){movie.currentTime=0;if(!paused)movie.play().catch(()=>pause(true))}
   else movie.pause();
 }
}
function pause(value){
 paused=value;
 document.body.classList.toggle('paused',value);
 motion.textContent=value?'▷ Play':'Ⅱ Pause';
 motion.setAttribute('aria-label',value?'Play animation':'Pause animation');
 if(movie && index===4){if(value)movie.pause();else movie.play().catch(()=>pause(true))}
}
function advance(now){
 if(!paused && !document.hidden){
  position+=Math.min(100,now-(previous||now));
  if(position>=times[index])show((index+1)%reel.length);
  tabs[index].firstChild.style.transform='scaleX('+(position/times[index])+')';
 }
 previous=now;requestAnimationFrame(advance)
}
motion.onclick=()=>pause(!paused);
show(0);pause(paused);requestAnimationFrame(advance);
stage.onpointermove=e=>{if(calm.matches||e.pointerType==='touch'||paused)return;let r=stage.getBoundingClientRect();stage.style.setProperty('--ry',((e.clientX-r.left)/r.width-.5)*9+'deg');stage.style.setProperty('--rx',(.5-(e.clientY-r.top)/r.height)*7+'deg')};
stage.onpointerleave=()=>stage.removeAttribute('style');
if(copy)copy.onclick=async()=>{try{await navigator.clipboard.writeText(document.querySelector('#command').textContent);copy.textContent='Copied'}catch{const r=document.createRange();r.selectNodeContents(document.querySelector('#command'));const s=getSelection();s.removeAllRanges();s.addRange(r);copy.textContent='Selected. Press Ctrl+C.'}}