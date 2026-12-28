(function () {
  'use strict';

  if (!window.IntersectionObserver || !window.ResizeObserver || !window.matchMedia) return;
  const reduced = matchMedia('(prefers-reduced-motion: reduce)');
  const root = document.documentElement;
  const palette = {};
  function colors() {
    const scheme = root.dataset.theme || getComputedStyle(root).colorScheme;
    palette.light = scheme === 'light' || (scheme !== 'dark' && matchMedia('(prefers-color-scheme: light)').matches);
    const probe = document.createElement('span');
    document.body.append(probe);
    for (const key of ['bg', 'surface', 'text', 'ink', 'yellow', 'browsers', 'packages', 'containers', 'agents']) {
      probe.style.color = 'var(--' + key + ')';
      palette[key] = getComputedStyle(probe).color;
    }
    probe.remove();
  }
  colors();
  window.addEventListener('themechange', colors);

  const fragment = `#version 300 es
precision highp float;
out vec4 pixel;
uniform vec2 size;
uniform float time, spin, level, day;
uniform vec3 ripple, porcelain, water, lamp, paper, chip, tab;
uniform vec4 debris[5];
mat2 turn(float a){
  float s=sin(a), c=cos(a);
  return mat2(c,s,-s,c);
}
float hash(vec2 p){
  vec3 h=fract(p.xyx*.1031);
  h+=dot(h,h.yzx+33.33);
  return fract((h.x+h.y)*h.z);
}
float noise(vec2 p){
  vec2 i=floor(p), f=fract(p);
  f=f*f*(3.-2.*f);
  return mix(mix(hash(i),hash(i+vec2(1,0)),f.x),
             mix(hash(i+vec2(0,1)),hash(i+1.),f.x),f.y);
}
float box(vec2 p,vec2 b){
  vec2 q=abs(p)-b;
  return length(max(q,0.))+min(max(q.x,q.y),0.);
}
float mask(float d){return 1.-smoothstep(-.65,.65,d);}
// Advect the wave crests along logarithmic spirals.
vec2 flow(vec2 p){
  float r=length(p);
  return turn(2.9*log(1.+r/35.)+spin*.63)*p;
}
float heightAt(vec2 p){
  float r=length(p);
  vec2 q=flow(p);
  float n=noise(q/64.+time*.11);
  float d=length(p-ripple.xy)-ripple.z*112.;
  return -4400./(r+39.)+3.1*n+noise(q/24.+n)+.24*noise(q/10.)
    +sin(r*.22+spin*3.+n*5.)*1.2*exp(-r*.008)
    +1.6*sin(d*.38)*exp(-abs(d)*.036-ripple.z*1.5);
}
vec3 drain(vec2 p,vec3 base){
  float r=length(p);
  if(r>58.) return base;
  float a=atan(p.y,p.x);
  float band=sin(a*4.+.45*sin(a*9.)+sin(r*.58)*.65);
  float metal=.51+.38*band+.14*cos(r*1.45)+.11*cos(3.*r);
  vec3 steel=mix(vec3(.035,.06,.09),vec3(.94,.98,1.),metal);
  steel+=lamp*pow(max(0.,cos(a*6.+r*.16)),18.)*.6;
  steel*=.42+.58*smoothstep(32.,36.,r);
  steel+=.52*mask(abs(r-46.)-.65)+.36*mask(abs(r-33.)-.55);
  steel*=1.-.66*mask(abs(r-43.)-.35);
  vec3 hole=vec3(.012,.023,.034)+.16*steel*smoothstep(23.,32.,r);
  vec2 b=turn(.52)*p;
  float rail=min(abs(b.x),abs(b.y));
  float t=abs(b.x)<abs(b.y)?b.x:b.y;
  hole=mix(hole,vec3(.34+.29*cos(t*1.1+1.)+.15*sin(r*.31))+.28*steel,mask(rail-3.));
  base*=1.-.55*mask(r-49.);
  return mix(base,mix(hole,steel,smoothstep(30.,31.,r)),mask(r-47.));
}
vec3 object(vec2 p,vec3 base,int i){
  vec4 item=debris[i];
  if(item.w<.01) return base;
  vec2 q=turn(item.z)*(p-item.xy)/item.w;
  if(max(abs(q.x),abs(q.y))>42.) return base;
  bool board=i==1, win=i==3;
  vec2 extent=board?vec2(14.):win?vec2(25,17):vec2(19,16);
  float d=box(q,extent)-2.;
  base*=.68+.32*smoothstep(-2.,10.,box(q+vec2(-2,7),extent));
  vec3 ink=vec3(.06,.08,.12);
  vec3 c;
  if(board){
    vec2 u=abs(q);
    float pins=mask(max(abs(max(u.x,u.y)-18.)-2.8,abs(mod(min(u.x,u.y),5.)-2.5)-1.3));
    base=mix(base,vec3(.95,.8,.49),pins*(1.-step(13.,min(u.x,u.y))));
    c=mix(chip,ink,mask(box(q,vec2(10))));
    c+=.88*mask(length(q-vec2(-6,6))-1.6)+.28*mask(box(q+vec2(0,3),vec2(5,.6)));
  }else if(win){
    c=mix(ink,tab,step(8.,q.y));
    c+=mask(length(vec2(mod(q.x,6.)-3.,q.y-13.))-1.45)*step(q.x,-6.);
    c+=vec3(.65,.96,.88)*max(mask(abs(abs(q.y)-q.x-15.)-1.)*step(abs(q.y),5.),mask(box(q-vec2(-5,-4),vec2(4,1))));
  }else{
    c=mix(paper,lamp,.49)+.12*sign(q.x);
    c*=1.-.32*step(8.,q.y);
    c=mix(c,vec3(1,.91,.69),mask(abs(q.x)-4.)*step(1.,q.y));
    c*=1.-.75*mask(box(q-vec2(10,-9),vec2(5,3)))*step(.38,fract(q.x*.44));
  }
  c=mix(ink,c,mask(d+1.5))+.44*mask(abs(d+2.)-.45)*step(0.,q.y);
  return mix(base,c,mask(d));
}
void main(){
  vec2 p=(gl_FragCoord.xy-size*vec2(.5,.59))*380./size.y;
  float r=length(p);
  float shore=min(size.x*190./size.y-abs(p.x),190.-abs(p.y+34.2));
  float wet=smoothstep(0.,.12,level)*smoothstep(0.,12.,shore-12.-(1.-level)*160.);
  float h=heightAt(p);
  vec2 slope=vec2(heightAt(p+vec2(1,0)),heightAt(p+vec2(0,1)))-h;
  slope*=wet;
  vec2 floorP=p-32.*slope*smoothstep(45.,125.,r);
  vec2 tile=abs(mod(floorP+58.,116.)-58.);
  float seam=max(tile.x,tile.y);
  vec3 base=porcelain*(.96+.04*noise(floorP*.011));
  base*=1.-.19*smoothstep(55.,57.,seam);
  base+=.065*mask(abs(seam-54.6)-.4);
  base*=.65+.35*smoothstep(40.,93.,length(p+vec2(-3,7)));
  base=drain(p,base);
  float depth=wet*smoothstep(28.,112.,r);
  vec3 tint=mix(water*vec3(.14,.49,.53),water,day);
  base=mix(base,tint,depth*mix(.68,.33,day));
  vec2 q=flow(p);
  float stream=noise(q/22.+noise(q/59.));
  float lace=noise(q/6.+stream*2.);
  float foam=smoothstep(.64,.93,stream*.72+lace*.28);
  vec2 refl=slope+p*.00039;
  vec3 light=mix(mix(lamp,vec3(1),.47),vec3(1.),day);
  float spec=pow(max(0.,1.-length(refl-vec2(-.14,.18))),17.);
  float windowLight=1.-smoothstep(.0,.08,box(refl-vec2(-.18,.14),vec2(.15,.095)));
  float glint=pow(max(0.,1.-length(refl-vec2(.14,-.15))),33.);
  float surface=wet*smoothstep(29.,48.,r);
  base+=surface*(light*(spec*.98+glint+.26*windowLight*day)
    +vec3(.77,.94,1.)*(foam*.64+.15*stream-.08)-.24*slope.y);
  float lip=exp(-abs(shore-8.)*.23);
  base=base*(1.-.36*exp(-abs(shore-15.)*.12))+light*(lip*.46+.09*exp(-shore*.04));
  for(int i=0;i<5;i++) base=object(p,base,i);
  pixel=vec4(base+(hash(gl_FragCoord.xy)-.5)*.013,1.);
}`;

  function basin(footer) {
    const canvas = document.createElement('canvas');
    const options = {antialias:false, powerPreference:'low-power', preserveDrawingBuffer:reduced.matches};
    if (!location.search.includes('3d=on')) options.failIfMajorPerformanceCaveat = true;
    const gl = canvas.getContext('webgl2', options);
    if (!gl) return;
    const program = gl.createProgram();
    function shader(type, code) {
      const s = gl.createShader(type);
      gl.shaderSource(s, code);
      gl.compileShader(s);
      gl.attachShader(program, s);
      gl.deleteShader(s);
    }
    shader(gl.VERTEX_SHADER, `#version 300 es
    void main(){
      gl_Position=vec4(gl_VertexID==1?3.:-1.,gl_VertexID==2?3.:-1.,0,1);
    }`);
    shader(gl.FRAGMENT_SHADER, fragment);
    gl.linkProgram(program);
    if (!gl.getProgramParameter(program, gl.LINK_STATUS)) return;
    gl.useProgram(program);
    const u = {};
    for (const name of 'size time spin level day ripple porcelain water lamp paper chip tab debris'.split(' ')) {
      u[name] = gl.getUniformLocation(program, name);
    }
    const band = document.createElement('div');
    const button = document.createElement('button');
    button.type = 'button';
    button.className = 'flush';
    const label = 'Go on. Flush.';
    button.textContent = label;
    button.setAttribute('aria-live', 'polite');
    canvas.setAttribute('aria-hidden', 'true');
    band.className = 'basin';
    band.append(canvas, button);
    footer.classList.add('plumbed');
    footer.prepend(band);

    let visible = false, frame = 0, last = 0, quality = 1, heavy = 0, stalled = 0;
    let time = 0, spin = 0, start = -10, wave = -10, x = 0, y = 0;
    const items = new Float32Array(20);
    const clamp = n => Math.min(1, Math.max(0,n));
    function schedule() {
      if (visible && !document.hidden && !frame) frame = requestAnimationFrame(draw);
    }
    function paint() {
      for (const [name, key] of Object.entries({
        porcelain:palette.light?'surface':'bg', water:'browsers', lamp:'yellow',
        paper:'containers', chip:'packages', tab:'agents'
      })) gl.uniform3fv(u[name], palette[key].match(/\d+/g).slice(0,3).map(v => v/255));
      gl.uniform1f(u.day, Number(palette.light));
      schedule();
    }
    function draw(now) {
      frame = 0;
      const elapsed = last ? now-last : 0;
      last = now;
      // One slow frame means nothing. Many in a row mean a slow graphics card.
      heavy = elapsed > 24 ? heavy+1 : Math.max(0,heavy-1);
      if (heavy > 20) quality = .5;
      stalled = elapsed > 110 ? stalled+1 : 0;
      const calm = stalled > 8 && !location.search.includes('3d=on');
      const ratio = Math.min(2, devicePixelRatio)*quality;
      const w = Math.round(band.clientWidth*ratio), h = Math.round(band.clientHeight*ratio);
      if (canvas.width !== w || canvas.height !== h) {
        canvas.width = w;
        canvas.height = h;
        gl.viewport(0,0,w,h);
      }
      const dt = Math.min(.25,elapsed/1000);
      time += dt;
      const t = time-start;
      const frenzy = clamp(t*3)*clamp((3.6-t)*1.6);
      spin += dt*(.24+frenzy*3);
      const level = 1-clamp((t-1.6)/1.6)+clamp((t-4.4)/1.5);
      if (!reduced.matches) button.textContent = t>=3.1 && t<5.7?'Better.':label;
      for (let i=0;i<5;i++) {
        const sink = clamp((t-.44*i)/1.22);
        const radius = t<4.4 ? 1-sink*sink : 1;
        const scale = t<4.4 ? clamp(radius*3) : clamp((t-4.5-i*.14)*2);
        const angle = [.49,2.92,3.85,5.92,1.92][i]-spin*.49-sink*sink*2;
        const extent = Math.min(495, w/h*154)*(i===4?.64:1);
        items.set([Math.cos(angle)*extent*radius, Math.sin(angle)*(i===4?102:133)*radius,
          .38*Math.sin(angle*3+i)+spin*.33, scale*(i===4?.72:1)],i*4);
      }
      gl.uniform4fv(u.debris,items);
      gl.uniform2f(u.size,w,h);
      gl.uniform3f(u.ripple,x,y,time-wave);
      gl.uniform1f(u.time,time);
      gl.uniform1f(u.spin,spin);
      gl.uniform1f(u.level,level);
      gl.drawArrays(gl.TRIANGLES,0,3);
      // Far too slow: one still picture, until someone presses Flush.
      if (!reduced.matches && !(calm && t > 6)) schedule();
    }
    function refresh() {
      cancelAnimationFrame(frame);
      last = frame = 0;
      schedule();
    }
    new IntersectionObserver(([entry]) => {
      visible = entry.isIntersecting;
      refresh();
    }).observe(band);
    new ResizeObserver(schedule).observe(band);
    document.addEventListener('visibilitychange', refresh);
    window.addEventListener('themechange', paint);
    reduced.addEventListener('change', () => {
      start = wave = -10;
      button.textContent = label;
      refresh();
    });
    button.onclick = () => {
      if (reduced.matches) button.textContent = button.textContent === label?'Better.':label;
      else if (time-start>=5.9) { start = time; schedule(); }
    };
    function ripple(event) {
      if (reduced.matches || time-wave<.3) return;
      const rect = band.getBoundingClientRect();
      x = (event.clientX-rect.left-rect.width*.5)*380/rect.height;
      y = (.41-(event.clientY-rect.top)/rect.height)*380;
      wave = time;
    }
    band.addEventListener('pointermove', ripple);
    band.addEventListener('pointerdown', ripple);
    paint();
  }
  /* ---------- steam on the glass, and a squeegee ---------- */
  function steamUp(section) {
    const head = section.querySelector('.sec__head'), card = section.querySelector('.way');
    if (!head || !card || reduced.matches || location.hash === '#install') return;
    const glass = document.createElement('div');
    glass.className = 'steam';
    glass.setAttribute('aria-hidden', 'true');
    const fog = document.createElement('canvas'), tool = document.createElement('canvas');
    glass.append(fog, tool);
    section.classList.add('steaming');
    section.append(glass);
    const base = section.getBoundingClientRect(), a = head.getBoundingClientRect(), b = card.getBoundingClientRect();
    const pad = 16, W = Math.round(b.width+pad*2), H = Math.round(b.bottom-a.top+pad*2), ratio = Math.min(2, devicePixelRatio || 1);
    glass.style.left = b.left-base.left-pad+'px';
    glass.style.top = a.top-base.top-pad+'px';
    glass.style.width = W+'px';
    glass.style.height = H+'px';
    const [f, t] = [fog, tool].map(node => {
      node.width = W*ratio;
      node.height = H*ratio;
      const pen = node.getContext('2d');
      pen.scale(ratio, ratio);
      return pen;
    });
    const day = palette.light, mist = day ? '226,235,243' : '46,50,59', shine = day ? '255,255,255' : '255,232,190';
    const rnd = (i => () => { i = Math.imul(i^i>>>15, 1|i); i ^= i+Math.imul(i^i>>>7, 61|i); return ((i^i>>>14)>>>0)/4294967296; })(20261226);

    function bead(pen, x, y, r) {
      // Each drop bends the light: bright below, dark above, with one hard glint.
      const g = pen.createLinearGradient(0, y-r, 0, y+r);
      g.addColorStop(0, day ? 'rgba(76,102,132,.5)' : 'rgba(4,5,8,.75)');
      g.addColorStop(.55, 'rgba('+mist+',.35)');
      g.addColorStop(1, 'rgba('+shine+','+(day ? .95 : .5)+')');
      pen.fillStyle = g;
      pen.beginPath();
      pen.ellipse(x, y, r*.92, r*1.06, 0, 0, 7);
      pen.fill();
      if (r > 1.7) {
        pen.fillStyle = 'rgba('+shine+',.95)';
        pen.beginPath();
        pen.arc(x-r*.32, y-r*.38, r*.2, 0, 7);
        pen.fill();
      }
    }
    f.fillStyle = 'rgb('+mist+')';
    f.fillRect(0, 0, W, H);
    for (let i = 0; i < 46; i++) {
      const x = rnd()*W, y = rnd()*H, r = 60+rnd()*170, g = f.createRadialGradient(x, y, 0, x, y, r);
      const tone = i%2 ? shine : day ? '176,196,214' : '14,16,21';
      g.addColorStop(0, 'rgba('+tone+','+(day ? .2 : i%2 ? .05 : .2)+')');
      g.addColorStop(1, 'rgba('+tone+',0)');
      f.fillStyle = g;
      f.fillRect(x-r, y-r, r*2, r*2);
    }
    for (let i = Math.min(5200, W*H/62); i > 0; i--) bead(f, rnd()*W, rnd()*H, .5+Math.pow(rnd(), 5)*4.2);
    const runs = Array.from({length: Math.round(5+W/170)}, () => ({x: rnd()*W, y: rnd()*H*.5, r: 3.4+rnd()*3, v: 0, wait: rnd()*1.1}));

    function clear(draw) {
      f.globalCompositeOperation = 'destination-out';
      f.fillStyle = f.strokeStyle = '#000';
      draw();
      f.globalCompositeOperation = 'source-over';
    }
    // Two passes: across the top, a turn past the edge, and back along the bottom.
    const blade = H*.29+16;
    function pose(k) {
      const ease = n => n*n*(3-2*n);
      if (k < .46) { const n = ease(k/.46); return [-70+(W+150)*n, H*.26+Math.sin(n*9)*4, .1-.2*n]; }
      if (k < .54) { const n = ease((k-.46)/.08); return [W+80, H*(.26+.48*n), -.1+.2*n]; }
      const n = ease((k-.54)/.46);
      return [W+80-(W+190)*n, H*.74+Math.sin(n*8)*4, .1-.22*n];
    }
    function ends([x, y, turn], reach) { return [x+Math.sin(turn)*reach, y-Math.cos(turn)*reach, x-Math.sin(turn)*reach, y+Math.cos(turn)*reach]; }
    function squeegee([x, y, turn], away) {
      t.clearRect(0, 0, W, H);
      t.save();
      t.translate(x, y);
      t.rotate(turn);
      t.scale(away, 1);
      t.shadowColor = 'rgba(8,16,32,.45)';
      t.shadowBlur = 16;
      t.shadowOffsetX = 5*ratio;
      t.shadowOffsetY = 10*ratio;
      const steel = t.createLinearGradient(-24, 0, -6, 0);
      [[0, '#5d636d'], [.2, '#fff'], [.42, '#8f959f'], [.7, '#f4f6f9'], [1, '#4b505a']].forEach(([at, c]) => steel.addColorStop(at, c));
      const grip = t.createLinearGradient(0, -11, 0, 11);
      [[0, '#fff'], [.3, '#b9bfc9'], [.6, '#6a707b'], [1, '#d6dae1']].forEach(([at, c]) => grip.addColorStop(at, c));
      t.fillStyle = grip;
      t.beginPath(); t.roundRect(-150, -10, 132, 20, 10); t.fill();
      t.fillStyle = '#17181c';
      t.beginPath(); t.roundRect(-146, -12, 74, 24, 12); t.fill();
      t.fillStyle = steel;
      t.beginPath(); t.roundRect(-25, -blade, 20, blade*2, 7); t.fill();
      t.shadowColor = 'transparent';
      const rubber = t.createLinearGradient(-6, 0, 5, 0);
      [[0, '#c98a00'], [.4, '#ffdc7d'], [1, '#eeb024']].forEach(([at, c]) => rubber.addColorStop(at, c));
      t.fillStyle = rubber;
      t.beginPath(); t.roundRect(-6, -blade-3, 11, blade*2+6, 4); t.fill();
      t.restore();
    }

    let frame = 0, before = 0, began = 0, was = null, done = false, seen = false;
    function finish(now) {
      if (done) return;
      done = true;
      cancelAnimationFrame(frame);
      watch.disconnect();
      for (const type of ['pointerdown', 'keydown', 'focusin']) section.removeEventListener(type, stop);
      section.removeEventListener('pointermove', wipe);
      document.removeEventListener('click', jump, true);
      const drop = () => { glass.remove(); section.classList.remove('steaming'); };
      if (now === true || reduced.matches) drop();
      else glass.animate([{opacity: 1}, {opacity: 0}], {duration: 220}).onfinish = drop;
    }
    function stop() { finish(true); }
    function jump(event) { if (event.target.closest && event.target.closest('a[href="#install"]')) stop(); }
    function wipe(event) {
      if (event.pointerType === 'touch') return;
      const r = glass.getBoundingClientRect();
      clear(() => { f.beginPath(); f.arc(event.clientX-r.left, event.clientY-r.top, 30, 0, 7); f.fill(); });
    }
    function draw(now) {
      if (reduced.matches) return stop();
      const dt = Math.min(.05, (now-(before || now))/1000);
      before = now;
      for (const d of runs) {
        if ((d.wait -= dt) > 0) continue;
        d.v += (90+d.r*26-d.v)*dt*2.4;
        const y = d.y+d.v*dt;
        clear(() => { f.lineCap = 'round'; f.lineWidth = d.r*1.9; f.beginPath(); f.moveTo(d.x, d.y); f.lineTo(d.x+Math.sin(y*.06)*.8, y); f.stroke(); });
        d.x += Math.sin(y*.06)*.8;
        d.y = y;
        bead(f, d.x, d.y, d.r);
      }
      const k = began ? (now-began)/1750 : -.2;
      if (k >= 1) return finish();
      if (k > 0) {
        const at = pose(k), e = ends(at, blade);
        if (was) clear(() => {
          f.beginPath();
          f.moveTo(was[0], was[1]); f.lineTo(e[0], e[1]); f.lineTo(e[2], e[3]); f.lineTo(was[2], was[3]);
          f.closePath(); f.fill();
          f.lineWidth = 9; f.stroke();
        });
        // The blade leaves a wet line and a few drips along its lower end.
        if (rnd() < .5) bead(f, e[2]-3, e[3]+3, 1.2+rnd()*1.8);
        if (rnd() < .13 && runs.length < 26) runs.push({x: e[2], y: e[3], r: 2.6+rnd()*2, v: 30, wait: .05});
        was = e;
        squeegee(at, k < .5 ? 1 : -1);
      }
      frame = requestAnimationFrame(draw);
    }
    const watch = new IntersectionObserver(entries => {
      if (seen || !entries.some(entry => entry.isIntersecting)) return;
      seen = true;
      frame = requestAnimationFrame(now => { began = now+420; draw(now); });
    }, {rootMargin: '0px 0px -22% 0px'});
    watch.observe(glass);
    for (const type of ['pointerdown', 'keydown', 'focusin']) section.addEventListener(type, stop);
    section.addEventListener('pointermove', wipe);
    document.addEventListener('click', jump, true);
  }
  const install = document.querySelector('#install');
  if (install) new IntersectionObserver(([entry], observer) => {
    if (!entry.isIntersecting) return;
    observer.disconnect();
    // Someone who lands in the middle of the commands came to read them.
    if (entry.boundingClientRect.top > innerHeight*.3) steamUp(install);
  }, {rootMargin: '0px 0px 420px 0px'}).observe(install);

  const footer = document.querySelector('footer');
  if (footer) new IntersectionObserver(([entry], observer) => {
    if (!entry.isIntersecting) return;
    observer.disconnect();
    basin(footer);
  }, {rootMargin:innerHeight+'px 0px'}).observe(footer);
})();
