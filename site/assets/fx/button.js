(function () {
  'use strict';

  const sample = window.sample;
  const demo = document.getElementById('demo');
  if (!sample || !demo || !window.IntersectionObserver || !window.ResizeObserver ||
      !window.CSS || !CSS.supports('width','1cqw') || !window.WebGL2RenderingContext) return;
  const stage = demo.querySelector('.stage');
  const dial = stage.querySelector('.dial');
  const halves = [...dial.querySelectorAll('.dual button')];
  const reduce = matchMedia('(prefers-reduced-motion: reduce)');
  const canvas = document.createElement('canvas');
  canvas.className = 'glaze';
  canvas.setAttribute('aria-hidden','true');
  const forced = location.search.includes('3d=on');
  const options = {alpha:true, premultipliedAlpha:true, antialias:true, powerPreference:'low-power', preserveDrawingBuffer:reduce.matches};
  if (!forced) options.failIfMajorPerformanceCaveat = true;
  const gl = canvas.getContext('webgl2',options);
  if (!gl) return;

  // Work in the SVG's 600 units. Convert back to CSS pixels at the DOM boundary.
  const P = 1440, pi = Math.PI, tau = 2*pi;
  const {sin,cos,min,max,abs,sqrt,hypot} = Math;
  const clamp = t => max(0,min(1,t));
  const mix = (a,b,t) => a.map((v,i) => v+(b[i]-v)*t);
  const vertex = `#version 300 es
  precision highp float;
  layout(location=0) in vec3 point;
  layout(location=1) in vec3 normal;
  layout(location=2) in float shade;
  layout(location=3) in vec3 origin;
  layout(location=4) in vec3 rotation;
  layout(location=5) in vec4 shape;
  layout(location=6) in vec4 paint;
  layout(location=7) in vec4 sector;
  uniform mat3 scene;
  uniform int mesh;
  uniform float clock;
  out vec3 vPos, vNormal, local;
  flat out vec4 color;
  out float ao;
  mat3 turn(vec3 a) {
    vec3 c=cos(a),s=sin(a);
    mat3 x=mat3(1,0,0,0,c.x,s.x,0,-s.x,c.x);
    mat3 y=mat3(c.y,0,-s.y,0,1,0,s.y,0,c.y);
    mat3 z=mat3(c.z,s.z,0,-s.z,c.z,0,0,0,1);
    return z*y*x;
  }
  void main(){
    vec3 p=point,n=normal;
    ao=shade;
    color=paint;
    if(mesh==1){
      p=point*shape.xyz+normal*shape.w;
    }else if(mesh==2){
      // A ring section with a quarter-round shoulder and closed ends.
      float a=sector.x+sector.y*point.x;
      vec2 r=vec2(sin(a),-cos(a)), t=vec2(-r.y,r.x);
      float radius=mix(shape.x,shape.y,point.y)+normal.x*shape.w;
      float h=shape.z+point.z*shape.w;
      if(point.z < -1.5) h=0.;
      p=vec3(radius*r,h);
      n=vec3(normal.y*r+normal.x*0.+normal.z*t,shade);
      ao=mix(.52,1.,smoothstep(0.,shape.z,h));
      if(paint.w==6.){
        float q=a*9.-clock*6.+point.y*3.;
        p.z+=2.4*sin(q)+1.5*cos(5.*a+clock*3.);
        n.xy+=.31*sin(q)*r+.25*cos(q)*t;
      }
      if(sector.z>0.){
        float m=sector.x+sector.y*.5;
        vec2 axis=vec2(sin(m),-cos(m));
        vec3 pivot=vec3(axis*sector.w,shape.z*.5);
        float f=sector.z;
        p=pivot+(p-pivot)*(1.-f)-vec3(axis*(sector.w-112.),shape.z+18.)*f;
        mat3 spin=turn(vec3(f*1.6,f, f*f*3.));
        p=spin*p; n=spin*n;
      }
    }else{
      p*=shape.xyz;
      n/=shape.xyz;
      if(mesh==3 && sector.x!=0.) p.x+=sector.x;
    }
    mat3 model=turn(rotation);
    local=model*p+origin;
    vPos=scene*local;
    vNormal=scene*model*n;
    float w=1.-vPos.z/1440.;
    gl_Position=vec4(vPos.xy*vec2(1.,-1.)/384.,-vPos.z/650.,w);
  }`;
  const fragment = `#version 300 es
  precision highp float;
  in vec3 vPos, vNormal, local;
  flat in vec4 color;
  in float ao;
  uniform bool night;
  uniform float progress;
  uniform vec3 gold;
  out vec4 outColor;
  float band(float x,float size,float blur){
    return 1.-smoothstep(size-blur,size+blur,abs(x));
  }
  vec3 studio(vec3 r){
    float y=r.y-.17*r.x;
    vec3 sky=vec3(.68,.78,.92)*(1.-smoothstep(-.55,.12,y));
    vec3 room=sky+vec3(.085,.095,.12);
    room+=vec3(.8,.83,.87)*band(y-.37,.19,.08);
    room+=.52*band(y-.83,.045,.025);
    room*=1.-.86*band(r.x-.57,.075,.025);
    float edge=band(y+.16,.025,.014)+band(y-.65,.015,.01);
    float strip=band(r.x-.79+.18*r.y,.038,.022);
    if(night){
      float lamp=length((r.xy-vec2(-.38,-.73))*vec2(.8,1.3));
      room=room*.36+vec3(1.,.75,.37)*(.7*band(lamp,.39,.27)+4.*band(lamp,.19,.045));
      room+=vec3(.55,.81,1.)*(strip*2.4+edge*1.55);
    }else{
      vec2 uv=vec2(r.x+.15*r.y,r.y-.22*r.x)+vec2(.62,.42);
      float panes=band(uv.x,.35,.035)*band(uv.y,.31,.038);
      panes*=(1.-.86*band(uv.x,.021,.012))*(1.-.7*band(uv.y,.015,.012));
      room+=vec3(.9,.96,1.)*(panes*3.2+strip*1.6+edge*.8);
    }
    return room;
  }
  void main(){
    float mat=color.a;
    if(mat<0.){
      float a=clamp(ao,0.,1.)*(-mat);
      outColor=vec4(color.rgb*a,a);return;
    }
    vec3 N=normalize(vNormal), V=normalize(vec3(0,0,1440)-vPos);
    float facing=clamp(dot(N,V),0.,1.);
    float fres=pow(1.-facing,3.);
    vec3 R=reflect(-V,N);
    vec3 env=studio(R);
    vec3 L=normalize(vec3(-.46,-.8,.72));
    float key=max(0.,dot(N,L));
    float spec=max(0.,dot(R,L));
    vec3 base=color.rgb;
    if(mat==3.) {
      float stripe=smoothstep(.28,.42,fract((local.x+local.y)/10.));
      base=mix(base,base*.48,stripe);
    }
    vec3 diffuse=base*(.61+.51*key+.13*N.z);
    diffuse+=vec3(.06,.075,.1)*max(0.,N.y);
    if(night) diffuse*=vec3(1.,.95,.91)*(.73+.34*key);
    float gloss=(mat==2.||mat==3.)?.12:1.;
    vec3 c=diffuse+gloss*(env*(.078+.49*fres)+.32*pow(spec,16.)+.86*pow(spec,135.));
    if(mat==1.) c=env*.91+vec3(.07,.08,.09)+.2*fres;
    if(mat==4.){
      float a=atan(local.x,-local.y)/6.2831853+.5;
      a=fract(a+.5);
      c=a<progress ? gold*1.24+.24*pow(a/max(.001,progress),24.) : base*.45;
    }
    if(mat==5.) c=base*(.98+.25*key)+env*.13;
    if(mat==6.) c=base*(.64+.36*key)+vec3(.08,.21,.22)+env*(.24+.62*fres)+pow(spec,25.);
    if(mat==7.) {
      c=base*(.79+.24*key+.12*N.z)+env*(.065+.54*fres);
      c+=vec3(1.,.91,.62)*(.24*pow(spec,13.)+.82*pow(spec,105.));
      c+=vec3(.19,.12,.015)*band(facing-.55,.14,.13);
    }
    outColor=vec4(c*ao,1.);
  }`;
  const program = gl.createProgram();
  for (const [type,src] of [[gl.VERTEX_SHADER,vertex],[gl.FRAGMENT_SHADER,fragment]]) {
    const shader=gl.createShader(type);
    gl.shaderSource(shader,src);
    gl.compileShader(shader);
    gl.attachShader(program,shader);
    gl.deleteShader(shader);
  }
  gl.linkProgram(program);
  if (!gl.getProgramParameter(program,gl.LINK_STATUS)) return;
  gl.useProgram(program);
  const loc = name => gl.getUniformLocation(program,name);
  const uniforms = ['scene','mesh','night','gold','progress','clock'].map(loc);
  gl.enable(gl.DEPTH_TEST);
  gl.enable(gl.BLEND);
  gl.blendFunc(gl.ONE,gl.ONE_MINUS_SRC_ALPHA);

  // Static indexed grids share one instance format.
  const meshes=[];
  const zero=[0,0,0], unit=[1,1,1,0], empty=[0,0,0,0];
  function mesh(type,build) {
    const points=[], indices=[];
    function grid(w,h,fill){
      const offset=points.length/7;
      for(let y=0;y<=h;y++) for(let x=0;x<=w;x++){
        const i=points.length/7;
        points.push(...fill(x/w,y/h,x,y));
        if(x && y) indices.push(i-w-2,i-w-1,i,i,i-1,i-w-2);
      }
    }
    build(grid);
    const vao=gl.createVertexArray();
    gl.bindVertexArray(vao);
    function buffer(target,data){
      const b=gl.createBuffer();
      gl.bindBuffer(target,b);
      gl.bufferData(target,data,gl.STATIC_DRAW);
    }
    buffer(gl.ELEMENT_ARRAY_BUFFER,new Uint16Array(indices));
    buffer(gl.ARRAY_BUFFER,new Float32Array(points));
    function attr(i,size,stride,start){
      gl.enableVertexAttribArray(i);
      gl.vertexAttribPointer(i,size,gl.FLOAT,false,stride*4,start*4);
      if(i>=3) gl.vertexAttribDivisor(i,1);
    }
    attr(0,3,7,0);attr(1,3,7,3);attr(2,1,7,6);
    const stream=gl.createBuffer();
    gl.bindBuffer(gl.ARRAY_BUFFER,stream);
    attr(3,3,18,0);attr(4,3,18,3);attr(5,4,18,6);attr(6,4,18,10);attr(7,4,18,14);
    const data=new Float32Array(18*256);
    let count=0;
    meshes.push(()=>{
      if(!count) return;
      gl.bindVertexArray(vao);
      gl.bindBuffer(gl.ARRAY_BUFFER,stream);
      gl.bufferData(gl.ARRAY_BUFFER,data,gl.DYNAMIC_DRAW,0,count*18);
      gl.uniform1i(uniforms[1],type);
      gl.drawElementsInstanced(gl.TRIANGLES,indices.length,gl.UNSIGNED_SHORT,0,count);
      count=0;
    });
    return (pos,rot,size,rgb,material=0,sector=empty)=>{
      const i=count++*18;
      data.set(pos,i);data.set(rot,i+3);data.set(size,i+6);
      data.set(rgb,i+10);data[i+13]=material;data.set(sector,i+14);
    };
  }
  function lathe(profile,steps=144,half=0){
    return mesh(half?3:0,grid=>{
      grid(steps,profile.length-1,(u,v,i,j)=>{
        const a=u*(half?pi:tau)* (half||1);
        const [r,z,angle,ao=1]=profile[j], b=angle*pi/180;
        return [r*sin(a),-r*cos(a),z,sin(a)*sin(b),-cos(a)*sin(b),cos(b),ao];
      });
      if(half) grid(1,profile.length-1,(u,v,i,j)=>{
        const [r,z]=profile[j];
        return [0,(2*u-1)*r,z,-half,0,0,.6];
      });
    });
  }
  const shadow=lathe([[0,0,0,1],[.55,0,0,.93],[.7,0,0,.7],[.8,0,0,.38],[.9,0,0,.085],[1,0,0,0]],56);
  const body=lathe([[0,0,0,.8],[102,0,0,.8],[125,1,-8,.96],[155,7,-15],[165,12,-26],
    [170,15,-20],[174,16,0],[177,15,36],[179,12,80],[179,8,105,.87],[177,3,132,.76],[171,-2,160,.55],[0,-3,180,.35]]);
  const bezel=lathe([[0,18,0,.15],[117,18,0,.26],[120,21,-84,.52],[122,29,-56],
    [125,31,-22],[128,31,8],[131,30,32],[134,27,55],[136,21,82],[136,14,90,.72],
    [138,11,65,.55],[141,9,62],[141,7,100,.75],[138,5,140,.42],[0,4,180,.3]]);
  const dome=[[0,55,0],[24,54,-0+4],[52,51,9],[81,45,15],[96,40,22],[104,36,31],
    [110,31,46],[114,25,63],[116,18,80,.94],[116,5,90,.62],[113,1,135,.48],[0,1,180,.4]];
  const cap=lathe(dome), split=[lathe(dome,72,-1),lathe(dome,72,1)];
  const ball=lathe(Array.from({length:13},(_,i)=>[sin(pi*i/12),cos(pi*i/12),i*15]),20);
  const box=mesh(1,grid=>{
    for(let axis=0;axis<3;axis++) for(const sign of [-1,1]){
      grid(5,5,(u,v,i,j)=>{
        const steps=[-1,-.46,0,0,.46,1], p=[],n=[];
        p[axis]=n[axis]=sign;
        p[(axis+1)%3]=u<.5?-1:1;p[(axis+2)%3]=v<.5?-1:1;
        n[(axis+1)%3]=steps[i];n[(axis+2)%3]=steps[j];
        return [...p,...n.map(k=>k/hypot(...n)),1];
      });
    }
  });
  function wedgeMesh(steps){
    return mesh(2,grid=>{
      // radial fraction, bevel inset, height offset, normal
      const profile=[[0,0,-2,-1,0],[0,0,-1,-1,0],[0,.29,-.29,-.71,.71],[0,1,0,0,1],
        [1,-1,0,0,1],[1,-.29,-.29,.71,.71],[1,0,-1,1,0],[1,0,-2,1,0]];
      grid(steps,7,(u,v,i,j)=>{
        const [r,d,z,n,h]=profile[j];
        return [u,r,z,d,n,0,h];
      });
      for(const end of [0,1]) grid(1,3,(u,v,i,j)=>{
        const [r,d,z]=profile[i?7-j:j];
        return [end,r,z,d,0,end*2-1,0];
      });
    });
  }
  const short=wedgeMesh(12), long=wedgeMesh(144);
  function arc(a,b,r,R,h,c,mat=0,bevel=2,f=0,pos=zero){
    if(b-a<.003 || h<.1 || f>=1) return;
    (b-a>1?long:short)(pos,zero,[r,R,h,min(bevel,h*.8)],c,mat,[a,b-a,f,(r+R)/2]);
  }

  /* ---------- what the scene is made of ---------- */
  const kinds=sample.kinds, items=sample.items;
  const PLACE={editors:[-206,-145],build:[206,-145],browsers:[-252,0],packages:[252,0],models:[-206,145],containers:[206,145],agents:[0,252]};
  const rgb = hex => [1,3,5].map(i => parseInt(hex.slice(i,i+2),16)/255);
  const yellow=rgb('#ffc21f'), porcelain=[.93,.945,.965], chrome=[.8,.83,.87], ink=[.075,.08,.1];
  let night=false, plate=porcelain, deep=ink, water=[.5,.8,.92], shade=[.16,.23,.38], backdrop=porcelain;
  function readTheme(){
    const probe=document.createElement('i');
    probe.style.color='var(--bg)';
    document.body.append(probe);
    backdrop=getComputedStyle(probe).color.match(/[\d.]+/g).slice(0,3).map(v=>v/255);
    probe.remove();
    night=backdrop[0]<.5;
    plate=night?[.085,.092,.115]:[.94,.955,.975];
    water=night?[.06,.36,.44]:[.47,.77,.9];
    shade=night?[0,0,0]:[.16,.23,.38];
    for(const kind of kinds) kind.rgb=rgb(kind.color);
    for(const item of items) item.rgb=rgb(item.color);
  }

  // The same turns as in the vertex shader: about x, then y, then z.
  function turn([x,y,z]){
    const a=cos(x),b=sin(x),c=cos(y),d=sin(y),e=cos(z),f=sin(z);
    return [e*c,e*d*b-f*a,e*d*a+f*b, f*c,f*d*b+e*a,f*d*a-e*b, -d,c*b,c*a];
  }
  const apply=(m,[x,y,z]) => [m[0]*x+m[1]*y+m[2]*z,m[3]*x+m[4]*y+m[5]*z,m[6]*x+m[7]*y+m[8]*z];
  // One toy is many parts that share a place and a turn. A part may have a turn of its own in the plane.
  function toy(at,rot,scale,build){
    const m=turn(rot);
    build((draw,offset,size,color,mat=7,roll=0)=>{
      const p=apply(m,offset).map((v,i)=>at[i]+v*scale);
      let r=rot;
      if(roll){
        const c=cos(roll),s=sin(roll);
        const k=[m[0]*c+m[1]*s,m[1]*c-m[0]*s,m[2],m[3]*c+m[4]*s,m[4]*c-m[3]*s,m[5],m[6]*c+m[7]*s,m[7]*c-m[6]*s,m[8]];
        r=[Math.atan2(k[7],k[8]),Math.asin(max(-1,min(1,-k[6]))),Math.atan2(k[3],k[0])];
      }
      draw(p,r,size.map(v=>v*scale),color,mat);
    });
  }
  const white=[.95,.96,.98];
  const TOYS={
    build(part,c){ for(let i=-1;i<2;i++) part(box,[i*2,i*-2,i*13],[21,21,2.2,2.6],mix(c,white,.16*(i+1))); },
    packages(part,c){
      part(box,[0,0,0],[18,18,18,3],c);
      part(box,[0,0,0],[5,18.3,18.3,3],mix(c,white,.62));
      part(box,[9,9,21.2],[5,3,.2,.6],white,2);
    },
    containers(part,c){
      for(const [x,y,t] of [[-13,12,0],[14,12,.22],[0,-9,.42]]){
        const k=mix(c,white,t);
        part(box,[x,y,0],[10,7.6,13,1.6],k);
        for(let i=-1;i<2;i++) part(box,[x+i*6.4,y,0],[.7,8.1,13.6,1.5],mix(k,ink,.16));
      }
    },
    agents(part,c){
      part(box,[0,0,0],[22,15,2.6,3.4],c);
      part(box,[-12,17,0],[4,4,2.2,2.4],c,7,pi/4);
      part(box,[-9,-4,7],[1.2,6,.6,1.6],white,7,-pi/4);
      part(box,[-9,4,7],[1.2,6,.6,1.6],white,7,pi/4);
      part(box,[9,8,7],[6,1.2,.6,1.6],white);
    },
    models(part,c){
      for(let i=-1.5;i<2;i++) for(const s of [-1,1]){
        part(box,[i*9,s*22,-1],[1.6,5,.7,.9],chrome,1);
        part(box,[s*22,i*9,-1],[5,1.6,.7,.9],chrome,1);
      }
      part(box,[0,0,0],[16,16,3,3],c);
      part(box,[0,0,6.4],[7,7,.6,1.4],mix(c,white,.7));
      part(ball,[-12.5,-12.5,6],[1.9,1.9,1],white);
    },
    browsers(part,c){
      part(box,[0,0,0],[24,17.5,2.4,3.2],c);
      part(box,[0,4.4,5],[21,10.4,.6,1.2],white);
      for(let i=0;i<3;i++) part(ball,[-19+i*6.5,-14,5.4],[2.1,2.1,2.1],[rgb('#ff5a5c'),yellow,rgb('#35c759')][i]);
      part(box,[-8,2,6.6],[9,1.4,.3,.7],mix(c,white,.35),2);
      part(box,[-4,8,6.6],[13,1.4,.3,.7],mix(c,white,.6),2);
    },
    editors(part,c){
      for(const s of [-1,1]){
        part(box,[s*19,-6.6,0],[2.2,8,4,2.6],c,7,s*-pi/4.3);
        part(box,[s*19,6.6,0],[2.2,8,4,2.6],c,7,s*pi/4.3);
      }
      part(box,[0,0,0],[2.2,17,4,2.6],mix(c,white,.45),7,.32);
    }
  };
  const REST={build:[-1.05,.28,.5],packages:[-.62,.62,.12],containers:[-.42,-.5,.06],agents:[-.2,.34,.06],models:[-.52,-.42,.3],browsers:[-.22,.5,-.06],editors:[-.25,.42,-.04]};
  // Junk that drifts between the toys. A fixed recipe, so that it looks the same on every visit.
  const junk=Array.from({length:22},(_,i)=>({
    r:164+(i*61)%64, a:i*2.399, z:-70+(i*47)%150, size:2.6+(i*29)%5, spin:.2+(i%5)*.13, form:i%4, kind:i%7
  }));

  /* ---------- motion ---------- */
  function spring(x,k=90,d=13){ return {x,v:0,goal:x,k,d}; }
  function step(s,dt){
    if(reduce.matches){ s.x=s.goal; s.v=0; return; }
    const n=Math.ceil(dt/.008), h=dt/n;
    for(let i=0;i<n;i++){ s.v+=((s.goal-s.x)*s.k-s.v*s.d)*h; s.x+=s.v*h; }
  }
  const tilt=spring(.12,60,13), leanX=spring(0,50,9), leanY=spring(0,50,9), size=spring(1,110,14), dish=spring(1,70,13),
    press=spring(0,420,20), pale=spring(0,60,15), out=spring(1,34,10), level=spring(0,40,11), left=spring(0,300,17), right=spring(0,300,17);
  const moving=[tilt,leanX,leanY,size,dish,press,pale,out,level,left,right];
  items.forEach(item=>{ item.h=spring(0,120,13); item.lift=spring(0,200,15); item.sink=0; });
  kinds.forEach(kind=>{ kind.h=spring(0,120,13); });
  const drops=[];
  let last='', hover=null, clock=0, before=0, frame=0, visible=true, ratio=min(2,devicePixelRatio||1), slow=0, count=0, rich=true, alive=true;
  const aim={x:0,y:0,on:false};
  let scene=[1,0,0,0,1,0,0,0,1];

  function angles(){
    const total=items.reduce((sum,item)=>sum+item.now,0)||1;
    let a=0;
    for(const kind of kinds){
      kind.from=a;
      for(const item of kind.items){ item.from=a; a+=item.now/total*tau; item.to=a; }
      kind.to=a;
    }
  }
  function burst(){
    if(reduce.matches) return;
    for(let i=0;i<46;i++){
      const a=i*2.399, out=70+(i*37)%150;
      drops.push({p:[sin(a)*122,-cos(a)*122,20],v:[sin(a)*out,-cos(a)*out,330+(i*53)%260],s:3+(i*17)%6,c:i%3?water:kinds[i%7].rgb});
    }
  }

  function advance(dt,state){
    const map=state==='scan'||state==='review'||state==='count'||state==='clean';
    if(state!==last){
      if(state==='done'){ press.v=620; burst(); }
      if(state==='clean') items.forEach(item=>{ item.sink=0; });
      if(state==='scan') items.forEach(item=>{ item.sink=0; item.h.x=item.h.v=0; });
      if(state!=='review') hover=null;
      last=state;
    }
    tilt.goal=map?.5:.13;
    leanX.goal=aim.on?aim.y*(map?-.05:-.14):0;
    leanY.goal=aim.on?aim.x*(map?.07:.17):0;
    size.goal=map?.84:1;
    dish.goal=map?1.66:1;
    pale.goal=state==='idle'?0:1;
    out.goal=state==='idle'?1:0;
    level.goal=state==='clean'?1:0;
    press.goal=dial.querySelector('.face-scan:active,.face-count:active')?-24:0;
    left.goal=state==='review'&&halves[0].getAttribute('aria-pressed')==='true'?-11:0;
    right.goal=state==='review'&&halves[1].getAttribute('aria-pressed')==='true'?-11:0;
    moving.forEach(s=>step(s,dt));
    const plain=state==='scan';
    for(const kind of kinds){
      let any=false;
      for(const item of kind.items){
        const gone=sample.gone(item), on=sample.picked(item), tall=13+37*sqrt(item.size/84);
        if(!gone) any=true;
        item.on=on||plain;
        item.h.goal=map&&item.now>.05?(plain?tall*min(1,item.now/item.size):item.risk==='danger'?7:on?tall:8):0;
        item.lift.goal=hover===item?(item.risk==='danger'?3:11):0;
        step(item.h,dt); step(item.lift,dt);
        item.sink=gone?min(1,reduce.matches?1:item.sink+dt/.85):0;
      }
      kind.h.goal=map&&any&&kind.to-kind.from>.01?11:0;
      step(kind.h,dt);
    }
    for(let i=drops.length-1;i>=0;i--){
      const d=drops[i];
      d.v[2]-=1150*dt;
      for(let k=0;k<3;k++) d.p[k]+=d.v[k]*dt;
      if(d.p[2]<-10) drops.splice(i,1);
    }
  }

  /* ---------- drawing ---------- */
  function paint(state){
    const map=state!=='idle'&&state!=='done', S=size.x, D=dish.x, a=tilt.x+leanX.x, b=leanY.x;
    const ca=cos(a),sa=sin(a),cb=cos(b),sb=sin(b);
    scene=[cb,sb*sa,-sb*ca,0,ca,sa,sb,-cb*sa,cb*ca];
    const lit=state==='scan'||state==='count'||state==='clean';
    angles();

    // The plate, its shadow, the bezel and the button.
    shadow([10,34,-42],zero,[D*205,D*205,1,0],shade,night?-.85:-.3);
    body([0,0,-10],zero,[D,D,1,0],plate,night?7:0);
    bezel(zero,zero,[S,S,S*.92,0],chrome,1);
    if(lit) arc(0,tau,141*S,146*S,15,night?[.3,.32,.36]:[.6,.63,.68],4,1.6);
    const color=mix(yellow,porcelain,clamp(pale.x)), rise=press.x;
    if(state==='review'){
      split[0]([0,0,left.x],zero,[S,S,S,0],mix(color,ink,left.x<-5?.12:0),7,[-1.2,0,0,0]);
      split[1]([0,0,right.x],zero,[S,S,S,0],mix(color,ink,right.x<-5?.12:0),7,[1.2,0,0,0]);
    }else cap([0,0,rise],zero,[S,S,S,0],color,7);
    if(level.x>.02) arc(0,tau,146*S,146*S+20*clamp(level.x),4+10*level.x,water,6,2);

    // The map: kinds inside, caches around them, their biggest folders outside.
    if(dish.x>1.05){
      const plain=state==='scan', shake=state==='count'?(1.25-sample.progress())*2.6:0;
      for(const kind of kinds){
        const g=.9/156;
        arc(kind.from+g,kind.to-g,144,171,kind.h.x,kind.rgb,7,2.6);
        for(const item of kind.items){
          const span=item.to-item.from, f=item.sink, locked=item.risk==='danger'&&!plain;
          if(span<.004||f>=1) continue;
          const go=f*f*1.9, up=item.lift.x+(item.on&&shake?sin(clock*47+item.size)*shake:0);
          const mat=locked?3:item.on?7:2, base=item.on||locked?item.rgb:mix(item.rgb,backdrop,night?.5:.45);
          const from=item.from+go, to=item.to+go, h=item.h.x*(1-f*.5), at=[0,0,up];
          arc(from+.9/205,to-.9/205,175,237,h,base,mat,3.2,f,at);
          let part=from;
          item.folders.forEach((folder,i)=>{
            const wide=span*folder.share, rest=i===item.folders.length-1;
            const tone=rest?mix(base,backdrop,.35):mix(base,white,i%2?0:.18);
            if(span>.07) arc(part+.8/258,part+wide-.8/258,241,275,h*(rest?.5:i?.66:.84),tone,mat,2.6,f,at);
            part+=wide;
          });
          if(item.on&&!plain&&!f) arc(from+.012,to-.012,278,282,h*.5+7,yellow,7,1.4,0,at);
          if(item.group===document.activeElement&&item.group.matches(':focus-visible'))
            arc(from+.004,to-.004,285,291,h*.5+12,night?white:ink,2,1,0,at);
        }
      }
    }

    // The toys and the junk, on their way in or out.
    const o=clamp(out.x);
    if(o>.01){
      kinds.forEach((kind,i)=>{
        const [x,y]=PLACE[kind.id], far=hypot(x,y), base=Math.atan2(x,-y);
        const e=clamp((out.x*1.5-i*.07)), t=reduce.matches?0:clock;
        let px=0, py=0;
        if(aim.on){
          const dx=x-aim.x*300, dy=y-aim.y*300, d=hypot(dx,dy)||1, push=26*Math.exp(-d*d/9000);
          px=dx/d*push; py=dy/d*push;
        }
        const angle=base+(1-e)*2.6, r=far*e*(1+.0*i), bob=sin(t*.9+i*1.9)*6;
        const at=[sin(angle)*r+px,-cos(angle)*r+py+bob,30*e+16*sin(t*.7+i)-30*(1-e)];
        const rest=REST[kind.id], rot=[rest[0]+.1*sin(t*.8+i*2)+py*.012,rest[1]+.2*sin(t*.6+i)+px*.014+(1-e)*5,rest[2]+.06*cos(t*.7+i*3)];
        const scale=1.14*sqrt(clamp(e));
        if(scale<.03) return;
        shadow([at[0]+9,at[1]+30-bob,-58],zero,[40*scale,34*scale,1,0],shade,(night?-.6:-.2)*e);
        toy(at,rot,scale,part=>TOYS[kind.id](part,kind.rgb));
      });
      if(rich) for(const j of junk){
        const t=reduce.matches?0:clock, e=clamp(out.x*1.4-.2), a=j.a+t*.035+(1-e)*3, r=j.r*e+(1-e)*60, s=j.size*e;
        if(s<.3) continue;
        const p=[sin(a)*r,-cos(a)*r+sin(t*.7+j.a)*5,j.z*e], rot=[t*j.spin+j.a,t*j.spin*.7,j.a], c=kinds[j.kind].rgb;
        if(j.form===0) box(p,rot,[s,s,s,s*.3],c,7);
        else if(j.form===1) ball(p,rot,[s*1.1,s*1.1,s*1.1,0],chrome,1);
        else if(j.form===2) box(p,rot,[s*.9,s*1.25,.3,.7],white,2);
        else box(p,rot,[s*1.7,s*.35,s*.35,s*.25],mix(c,white,.3),7);
      }
    }
    for(const d of drops) ball(d.p,zero,[d.s,d.s,d.s*1.25,0],d.c,6);

    gl.viewport(0,0,canvas.width,canvas.height);
    gl.clearColor(0,0,0,0);
    gl.clear(gl.COLOR_BUFFER_BIT|gl.DEPTH_BUFFER_BIT);
    gl.uniformMatrix3fv(uniforms[0],false,scene);
    gl.uniform1i(uniforms[2],night?1:0);
    gl.uniform3fv(uniforms[3],yellow);
    gl.uniform1f(uniforms[4],sample.progress());
    gl.uniform1f(uniforms[5],reduce.matches?0:clock);
    meshes.forEach((draw,i)=>{ gl.depthMask(i>0); draw(); });

    // The words ride on the button. Same camera, same turns, so they stay on it.
    const u=stage.clientWidth/600, spin='rotateX('+a.toFixed(4)+'rad) rotateY('+b.toFixed(4)+'rad) ';
    dial.style.transform=spin+'translateZ('+((56*S+(state==='review'?0:rise))*u).toFixed(2)+'px) scale('+S.toFixed(4)+')';
    halves[0].style.transform='translateZ('+(left.x*u).toFixed(2)+'px)';
    halves[1].style.transform='translateZ('+(right.x*u).toFixed(2)+'px)';
    mark(map);
  }

  // The kinds' own signs, painted flat on their ring.
  const marks=document.createElement('canvas'), pen=marks.getContext('2d');
  marks.className='marks';
  marks.setAttribute('aria-hidden','true');
  const signs=kinds.map(kind=>{
    const path=new Path2D();
    document.querySelectorAll('#i-'+kind.id+' path').forEach(node=>path.addPath(new Path2D(node.getAttribute('d'))));
    return path;
  });
  let marked=false;
  function mark(map){
    if(!map&&!marked) return;
    marks.width=marks.height=canvas.width;
    marked=map;
    if(!map) return;
    const k=canvas.width/768;
    const spot=(x,y,z)=>{
      const vx=scene[0]*x+scene[3]*y+scene[6]*z, vy=scene[1]*x+scene[4]*y+scene[7]*z, w=1-(scene[2]*x+scene[5]*y+scene[8]*z)/P;
      return [(vx/w+384)*k,(vy/w+384)*k];
    };
    pen.strokeStyle='#fff';
    pen.lineWidth=1.9;
    pen.lineCap=pen.lineJoin='round';
    kinds.forEach((kind,i)=>{
      if(kind.to-kind.from<.24||kind.h.x<6) return;
      const a=(kind.from+kind.to)/2, x=sin(a)*157.5, y=-cos(a)*157.5, z=kind.h.x+1;
      const o=spot(x,y,z), r=spot(x+10,y,z), d=spot(x,y+10,z), e=.095;
      pen.setTransform((r[0]-o[0])*e,(r[1]-o[1])*e,(d[0]-o[0])*e,(d[1]-o[1])*e,o[0],o[1]);
      pen.translate(-12,-12);
      pen.stroke(signs[i]);
    });
  }

  function loop(time){
    frame=0;
    if(!alive||!visible||document.hidden) return;
    const gap=time-before, dt=min(.05,max(.001,gap/1000));
    before=time;
    clock+=dt;
    const state=sample.state();
    advance(dt,state);
    paint(state);
    if(reduce.matches) return;
    // Without a graphics card the flat page is the better one, and soon.
    if(!forced&&gap<3000){
      slow+=gap; count++;
      const mean=slow/count;
      if(count>=8&&mean>110) return leave();
      if(count===45){
        slow=count=0;
        if(mean>60&&ratio<=1&&!rich) return leave();
        if(mean>28){ if(ratio>1){ ratio=max(1,ratio-.5); fit(); } else rich=false; }
      }
    }
    frame=requestAnimationFrame(loop);
  }
  function wake(){ if(!frame&&alive) { before=performance.now(); frame=requestAnimationFrame(loop); } }
  function fit(){
    const side=max(1,Math.round(stage.clientWidth*1.28*ratio));
    if(canvas.width!==side){ canvas.width=canvas.height=side; }
    stage.style.perspective=(stage.clientWidth*2.4)+'px';
    wake();
  }
  function leave(){
    alive=false;
    cancelAnimationFrame(frame);
    demo.classList.remove('enamel');
    canvas.remove();
    marks.remove();
    stage.style.perspective=stage.style.cursor=dial.style.transform='';
    halves.forEach(half=>{ half.style.transform=''; });
  }

  /* ---------- the pointer ---------- */
  // Cast a ray from the camera into the map and stop at the first slice it meets.
  function pick(event){
    const r=stage.getBoundingClientRect(), x=((event.clientX-r.left)/r.width-.5)*600, y=((event.clientY-r.top)/r.height-.5)*600;
    const back=v=>[scene[0]*v[0]+scene[1]*v[1]+scene[2]*v[2],scene[3]*v[0]+scene[4]*v[1]+scene[5]*v[2],scene[6]*v[0]+scene[7]*v[1]+scene[8]*v[2]];
    const eye=back([0,0,P]), way=back([x,y,-P]);
    for(let h=66;h>=0;h-=1.5){
      const t=(h-eye[2])/way[2], px=eye[0]+way[0]*t, py=eye[1]+way[1]*t, far=hypot(px,py);
      if(far<174||far>284) continue;
      const a=(Math.atan2(px,-py)+tau)%tau;
      const item=items.find(one=>a>=one.from&&a<one.to&&!sample.gone(one));
      if(item&&item.h.x+item.lift.x>=h) return item;
    }
    return null;
  }
  const hero=demo.closest('section')||demo;
  hero.addEventListener('pointermove',event=>{
    if(!alive||event.pointerType==='touch') return;
    const r=stage.getBoundingClientRect();
    aim.on=true;
    aim.x=max(-1.3,min(1.3,((event.clientX-r.left)/r.width-.5)*2));
    aim.y=max(-1.3,min(1.3,((event.clientY-r.top)/r.height-.5)*2));
    if(sample.state()!=='review') return;
    const item=event.target.closest('button,a')?null:pick(event);
    if(item===hover) return;
    hover=item;
    stage.style.cursor=item?'pointer':'';
    sample.describe(item);
    wake();
  });
  hero.addEventListener('pointerleave',()=>{
    aim.on=false;
    if(hover&&alive){ hover=null; stage.style.cursor=''; sample.describe(null); }
  });
  stage.addEventListener('click',event=>{
    if(!alive||sample.state()!=='review'||event.target.closest('button')) return;
    const item=pick(event);
    if(item) sample.toggle(item);
  });

  /* ---------- start ---------- */
  readTheme();
  demo.classList.add('enamel');
  stage.prepend(canvas,marks);
  canvas.addEventListener('webglcontextlost',event=>{ event.preventDefault(); leave(); });
  addEventListener('themechange',()=>{ if(alive){ readTheme(); wake(); } });
  reduce.addEventListener('change',wake);
  document.addEventListener('visibilitychange',wake);
  new ResizeObserver(()=>{ if(alive) fit(); }).observe(stage);
  new IntersectionObserver(([entry])=>{ visible=entry.isIntersecting; wake(); },{rootMargin:'80px'}).observe(stage);
  // With reduced motion nothing runs by itself, so draw again when the sample changes.
  new MutationObserver(()=>{ if(reduce.matches) wake(); })
    .observe(demo,{subtree:true,attributes:true,attributeFilter:['data-state','aria-checked','aria-pressed','d','class']});
  addEventListener('focusin',()=>{ if(reduce.matches) wake(); });
  fit();
})();
