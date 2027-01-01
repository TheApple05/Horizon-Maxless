// Background terrain for private Maxless worlds. Paired with islands.rs.
// Positions are camera-relative until a sample needs its integer XZ address.
// Keep the footprint math in sync with horizon-client/src/maxless/terrain/land.rs.
struct Params {
    rx: vec4f, ry: vec4f, rz: vec4f, eye: vec4f,
    base: vec4i, details: vec4f, fog_color: vec4f, fog: vec4f, center: vec4i,
    previous: vec4i, sky: vec4f,
}
@group(0) @binding(0) var<uniform> params: Params;
@group(0) @binding(1) var<storage, read> layers: array<vec4u>;
struct Out {
    @builtin(position) clip: vec4f,
    @location(0) ray: vec3f,
}
@vertex fn vs(@builtin(vertex_index) i: u32) -> Out {
    let p = vec2f(f32((i << 1u) & 2u), f32(i & 2u)) * 2.0 - 1.0;
    return Out(vec4f(p,0.,1.), p.x*params.rx.xyz + p.y*params.ry.xyz + params.rz.xyz);
}
// SplitMix64, little endian. WGSL guarantees wrapping u32 multiplication.
fn high(a: u32, b: u32) -> u32 {
    let ax = a & 65535u;
    let ay = a >> 16u;
    let bx = b & 65535u;
    let by = b >> 16u;
    let t = (ax * bx >> 16u) + ay * bx;
    return ay * by + (t >> 16u) + (((t & 65535u) + ax * by) >> 16u);
}
fn mul(a: vec2u, b: vec2u) -> vec2u {
    return vec2u(a.x * b.x, high(a.x, b.x) + a.y * b.x + a.x * b.y);
}
fn sx(x: i32) -> vec2u {
    return vec2u(u32(x), u32(x >> 31u));
}
fn fold(n: vec2u, b: u32) -> vec2u {
    return vec2u((n.x >> b) | (n.y << (32u-b)), n.y >> b) ^ n;
}
fn hash64(x: vec2u) -> vec2u {
    let a = mul(fold(x,30u), vec2u(0x1ce4e5b9u,0xbf58476du));
    let b = mul(fold(a,27u), vec2u(0x133111ebu,0x94d049bbu));
    return fold(b,31u);
}
fn abscissa(x: i32) -> vec2u { return mul(sx(x), vec2u(0x7f4a7c15u,0x9e3779b9u)); }
fn ordinate(z: i32) -> vec2u { return mul(sx(z), vec2u(0xd192ed03u,0xd1b54a32u)); }
fn unit(v: vec2u) -> f32 { return f32(v.y >> 8u) * (1. / 16777216.); }
fn noise(seed:vec2u, p:vec2i, period: i32) -> f32 {
    let g = (p - (p >> vec2u(31u) & vec2i(period-1))) / vec2i(period);
    let t = smoothstep(vec2f(0), vec2f(f32(period)), vec2f(p-g*period));
    let a = seed ^ abscissa(g.x);
    let b = seed ^ abscissa(g.x + 1);
    let c = ordinate(g.y);
    let d = ordinate(g.y+1);
    let top = mix(unit(hash64(a ^ c)),unit(hash64(b ^ c)),t.x);
    let bot = mix(unit(hash64(a ^ d)),unit(hash64(b ^ d)),t.x);
    return 2. * mix(top,bot,t.y) - 1.;
}
// The four-block backing grid also sees through to the mainland beyond
// the last saved band. Use canopy.rs's nine-block tree cells, including
// their negative coordinates. Test the crown's footprint at this
// resolution. This is a top surface, not a second mesh for the trunk.
fn treetop(seed: vec2u, p: vec2i, rate: u32, spruce: bool, birch: bool) -> u32 {
    let a = p-vec2i(1);
    let b = p+vec2i(4);
    let first = (a-((a>>vec2u(31u))&vec2i(8)))/9;
    let last = (b-((b>>vec2u(31u))&vec2i(8)))/9;
    var tallest = 0u;
    for (var z=first.y; z<=last.y; z++) {
        for (var x=first.x; x<=last.x; x++) {
            let h = hash64((seed ^ vec2u(3803,0)) ^ abscissa(x) ^ ordinate(z));
            // Remainders of h, h>>12 and h>>24. Reduce the high word
            // first. 2^32 and 2^20 are both 4 mod 9, 2^8 is 56 mod 100.
            let chance = ((h.x>>24u) + (h.y%100u)*56u)%100u;
            if (chance>=rate) { continue; }
            let high9 = (h.y%9u)*4u;
            let tree = vec2i(x,z)*9 + vec2i(i32((h.x%9u+high9)%9u),
                                             i32(((h.x>>12u)+high9)%9u));
            if (any(tree<a) || any(tree>b) || all(abs(tree)<vec2i(8))) { continue; }
            // A cell with a trunk or at least eight projected leaves.
            let covered = min(tree+vec2i(3),p+vec2i(4))-max(tree-vec2i(2),p);
            if (covered.x*covered.y < 8) { continue; }
            let kind = (h.x%6u + (h.y%6u)*4u)%6u;
            let height = select(4u,5u,birch || kind==0u) + kind%3u;
            tallest = max(tallest,select(height,5u+(h.x&3u),spruce));
        }
    }
    return tallest;
}
// The first row of a view that reaches sea level is the mainland.
// Use the same continental field, cuts and surface palette as land.rs.
fn continent(seed: vec2u, p: vec2i, crowns: bool) -> u32 {
    let coast = noise(seed ^ vec2u(11,0), p, 290);
    let hills = noise(seed ^ vec2u(23,0), p, 81);
    let crags = noise(seed ^ vec2u(37,0), p, 29);
    let ridge = 1. - abs(noise(seed ^ vec2u(41,0), p, 136));
    let uplift = smoothstep(0.,1.,(noise(seed ^ vec2u(53,0), p, 348) + .32) * 1.55);
    let climate = noise(seed ^ vec2u(71,0), p, 175);
    let highland = uplift * ridge * ridge * ridge * (41. + 24. * hills);
    var height = 69. + coast * 37. + hills * 11. + crags * 3.3 + highland;
    let river = abs(noise(seed ^ vec2u(79,0), p, 189) + .18 * noise(seed ^ vec2u(83,0), p, 61));
    let valley = smoothstep(0.,1.,(.18 - river) / .14) * (1. - smoothstep(0.,48.,highland));
    let shore = smoothstep(0.,1.,1. - abs(height - 62.) / 19.);
    height += shore * (6.5 * noise(seed ^ vec2u(89,0),p,42) + crags * 2.);
    height = mix(height, min(height,59. + 1.8 * crags), valley);
    let d = length(vec2f(p)) + smoothstep(10.,58.,f32(max(abs(p.x),abs(p.y)))) * (11.*hills + 5.*crags);
    let top = round(mix(76. + hills*2.5, height, smoothstep(10.,88.,d)));
    var skin = 6u;
    if (top < 62.) {
        skin = 11u;
    } else if (top <= 64.) {
        skin = select(12u,9u,hills + crags*.5 > .23);
    } else if (top >= 128. + trunc(hills * 6.)) {
        skin = 10u;
    } else if (top >= 115. && ridge > .82) {
        skin = 9u;
    } else {
        let spruce = climate < -.38;
        let birch = hills > .37 && climate > -.05;
        let forest = birch || climate > .18;
        skin = select(6u,4u,forest);
        if (spruce && crags > .32) { skin = 2u; }
        if (crowns) {
            let sparse = select(8u,11u,top>85. || hills>.09);
            let rate = select(select(sparse,83u,forest),72u,spruce);
            let crown_height = treetop(seed,p,rate,spruce,birch);
            if (crown_height!=0u) {
                let tint = select(13u,14u,spruce);
                return ((u32(top+66.)+crown_height)<<8u) | (tint<<16u) | (185u<<24u);
            }
        }
    }
    let shade = u32(176. + clamp(top-62.,-25.,35.) + crags*13.);
    return (u32(max(62.,top) + 66.) << 8u) | (skin << 16u) | (shade << 24u);
}

// Natural island footprint, crown, arch lip and keel at the cell center.
fn column(l:vec4u, p:vec2i) -> u32 {
    let seed = l.xy;
    if ((l.w & 131072u) != 0u) { return continent(seed, p, false); }
    let shift = vec2i(i32(l.w & 255u), i32((l.w >> 8u) & 255u));
    let warp = vec2i(vec2f(42. * noise(seed ^ vec2u(197,0), p, 213),
                     46. * noise(seed ^ vec2u(271,0), p, 181)));
    let q = p + shift + warp;
    let g = (q - (q >> vec2u(31u) & vec2i(159))) / 160;
    let h = hash64(seed ^ abscissa(g.x) ^ ordinate(g.y));
    if ((h.x & 15u)==0u) { return 0u; }
    let second = hash64(h);
    let r = vec2f(31.+32.*unit(h),25.+37.*unit(second));
    let jitter = vec2f((vec2u(h.x,second.x)>>vec2u(12u)) & vec2u(255u)) / 127.5 - 1.;
    let rel = vec2f(q-g*160) - 80. - jitter*(79. - 1.17*max(r.x,r.y));
    let sc = array<vec2f,4>(vec2f(0.,1.),vec2f(.6,.8),vec2f(-.6,.8),vec2f(.8,.6))[h.x&3u];
    let uv = (sc.y*rel + sc.x*vec2f(rel.y,-rel.x)) / r;
    let rad = dot(uv,uv);
    if (rad > 1.35) { return 0u; }
    let erosion = noise(seed ^ vec2u(293,0),p,27);
    let spine = noise(seed ^ vec2u(983,0),p,51);
    let shape = (second.y >> 4u) & 3u;
    let fault = uv.y + .27*uv.x + .25*spine;
    let ridge = smoothstep(0.,1.,1.-abs(fault + .19*erosion)*2.4);
    var inside = 1. - rad + .25*erosion + .10*spine;
    if (shape==0u) {
        let v = (uv+vec2f(-.78,.25*spine))/vec2f(.85,.56);
        inside = min(inside, dot(v,v) - .68 + .17*erosion);
    } else if (shape==1u) {
        inside -= 1.45*smoothstep(0.,1.,1.-abs(fault)*4.)*smoothstep(0.,1.,(uv.x+1.05)*1.3);
    }
    if ((l.w & 65536u)!=0u) {
        inside -= 1.4*(1.-smoothstep(48.,112.,length(vec2f(p))));
    }
    if (inside<=0.) { return 0u; }
    let third = hash64(second);
    let biome = ((third.x % 9u) + (third.y % 9u)*4u) % 9u;
    let stone = (inside<.15 && erosion+.45*spine > -.25) || (shape==3u && ridge>.85 && erosion>.12);
    let relief = clamp(params.details.x / 240., .55, 1.);
    let spread = min(params.details.x * .22, 100.);
    let mid = i32((unit(third) - .5)*spread+spine*4.);
    let turned = f32(((h.x >> 21u) | (h.y << 11u)) & 0xffffffu) / 16777216.;
    let shelf = smoothstep(0.,1.,inside * (2.8 + turned*3.2));
    let keel = smoothstep(0.,1.,1.-abs(uv.x+.32*uv.y+.34*spine-.24)*3.5);
    let crown = array<f32,4>(
        shelf * (7.+8.*spine)+ridge*inside*11.,
        shelf * (8.+12.*(uv.x+.5))+6.*erosion,
        shelf * (12.+7.*spine+6.*erosion),
        shelf * 7.+ridge*inside*22.+5.*spine)[shape];
    let top = mid+i32(round(relief*crown));
    let m = 1.-abs(erosion);
    var bottom = mid - i32(relief * (4.+16.*shelf+8.*inside+22.*keel*shelf
                            +9.*smoothstep(0.,1.,inside*2.)*m*m*m));
    if (shape==2u) {
        let h0 = (uv.y+.20*spine-.13)/.40;
        let span = 1.-h0*h0;
        if (span>0.) {
            let extent=i32(relief*(8.+7.*unit(h))*sqrt(span));
            let center=mid-i32(11.*relief);
            let hi=min(center+extent,top-4);
            if(hi>=bottom && hi>=center-extent && center-extent<=bottom){
                bottom=hi+1;
            }
        }
    }
    let skin=select(select(biome,10u,biome==3u && inside>.64),9u,stone);
    let shade=u32(clamp((.91+.11*erosion+.083*spine+.07*ridge+.05*inside)*185.,1.,255.));
    return u32(bottom+128) | (u32(top+128)<<8u) | (skin<<16u) | (shade<<24u);
}
fn material(voxel:u32, face:i32) -> vec3f {
    let shade=f32(voxel>>24u)*(1./185.);
    if(face<=0){
        // Same down, east/west and north/south shades as lod/mesh.rs.
        let dark=array<f32,3>(.5,.6,.8)[-face];
        return vec3f(.495*dark);
    }
    let skin=(voxel>>16u)&255u;
    let col = array<vec3f,15>(
        vec3f(.34,.49,.24),vec3f(.34,.49,.24),vec3f(.35,.23,.12),
        vec3f(.33,.46,.205),vec3f(.281,.416,.16),vec3f(.281,.416,.16),
        vec3f(.33,.46,.205),vec3f(.33,.46,.205),vec3f(.33,.46,.205),
        vec3f(.474,.467,.452),vec3f(.88),vec3f(.16,.34,.66),vec3f(.85,.81,.59),
        vec3f(.176,.296,.084),vec3f(.159,.251,.15))[skin];
    return col*shade;
}
// Three nested, world-aligned grids. Each 512 by 512 slice holds one
// 32-bit column per cell. Both axes and the belt index wrap in place.
@group(0) @binding(2) var<storage,read> samples:array<u32>;
@group(0) @binding(3) var<storage,read_write> generated:array<u32>;
const SIDE = 512;
const HALF = 256;
const REACH = 120.;
struct Grid { first:i32, rows:i32, width:i32 }
fn grid(level:i32) -> Grid {
    if (level == 0) { return Grid(0,10,8); }
    if (level == 1) { return Grid(10,18,16); }
    return Grid(28,36,32);
}
fn slice(g:Grid, i:i32) -> i32 {
    return g.first + (i + g.rows + params.center.w) % g.rows;
}
fn address(slot:i32, cell:vec2i) -> i32 {
    return (slot * SIDE + (cell.y & 511)) * SIDE + (cell.x & 511);
}
// While the mainland is nearby, four rows of the widest grid lie below
// the bottom of the world. Use those same pages for one 1024-square map
// of the ground. World coordinates keep both axes stable across rebases.
fn ground_address(cell:vec2i) -> i32 {
    let quadrant = ((cell.x >> 9u) & 1) + 2*((cell.y >> 9u) & 1);
    return address(slice(grid(2),quadrant-4),cell);
}

@compute @workgroup_size(8,8,1)
fn fill(@builtin(global_invocation_id) id:vec3u) {
    let g = grid(select(0, select(1,2,id.z>=28u), id.z>=10u));
    let i = params.base.z + i32(id.z) - g.first - g.rows/2;
    if (i<0) {
        if (id.z>=28u && i>=-4 && params.base.z<=14 && params.base.w>0 && (layers[0].w&131072u)!=0u) {
            let q = i+4;
            let cell = params.center.xy/4 + vec2i(id.xy) + vec2i(q&1,q>>1u)*SIDE - SIDE;
            let old = cell - params.previous.xy/4;
            if (params.previous.z>=0 && params.previous.z<=14 &&
                all(old>=vec2i(-SIDE)) && all(old<vec2i(SIDE))) { return; }
            generated[ground_address(cell)] = continent(layers[0].xy,cell*4,true);
        }
        return;
    }
    if (i>=params.base.w) { return; }
    let cell = params.center.xy/g.width + vec2i(id.xy) - HALF;
    let old = cell - params.previous.xy/g.width;
    let offset = i - params.previous.z + g.rows/2;
    if (offset>=0 && offset<g.rows && all(old>=vec2i(-HALF)) && all(old<vec2i(HALF))) {
        return;
    }
    // The ordinary quadtree samples the block at each cell's origin.
    let p = cell*g.width;
    generated[address(slice(g,i),cell)] = column(layers[i],p);
}

// Traverse columns only inside the elevation interval of this specific
// layer. Return the entry face and distance, or zero for an open sightline.
fn trace(i:i32, layer:vec4u, d:vec3f, delta:f32, inv_y:f32, far:f32) -> vec4f {
    let end = (abs(delta)+REACH)*inv_y;
    // Match the square footprint of the terrain tiles. Leave 128 blocks
    // for anchor drift, plus room for sub-block motion and rounding.
    let extent = min(end,far)*max(abs(d.x),abs(d.z));
    let tier = select(0, select(1,2,extent>=3966.), extent>=1918.);
    var g = grid(tier);
    let row = i - params.base.z;
    if (row < -g.rows/2 || row >= g.rows/2) {
        g = grid(select(2,1,row>=-9 && row<9));
    }
    if (extent>=8062. || row < -g.rows/2 || row >= g.rows/2) {
        // Beyond the resident grids use the same terrain at its projected
        // height. This route needs no pages or work queued by the camera.
        let t = abs(delta)*inv_y;
        if (t>far) { return vec4f(0); }
        let p = params.base.xy+vec2i(floor(params.eye.xz+t*d.xz));
        let v = column(layer,p);
        if (v==0u) { return vec4f(0); }
        return vec4f(material(v,select(1,0,d.y>0)),t);
    }
    let ground = tier==0 && i==0 && (layer.w&131072u)!=0u && params.base.z<=14;
    if (ground) { g.width = 4; }
    let start = max((abs(delta)-REACH)*inv_y,0.);
    let limit = min(end,far);
    let offset = params.eye.xz+vec2f(params.base.xy-params.center.xy);
    let col = (offset+d.xz*start)/f32(g.width);
    let grid_start = vec2i(floor(col));
    var cell = grid_start + params.center.xy/g.width;
    let stride = select(vec2i(-1),vec2i(1),d.xz>=vec2f(0));
    let span = f32(g.width)/max(abs(d.xz),vec2f(.0000001));
    var edge = start + span*abs(vec2f(grid_start + max(stride,vec2i(0))) - col);
    var t = start;
    var side = 0;
    let slot = slice(g,i);
    // The ray cannot traverse more than two sides of one square grid.
    for (var n=0; n<select(SIDE*2,SIDE*4,ground) && t<=limit; n++) {
        var addr = address(slot,cell);
        if (ground) { addr = ground_address(cell); }
        let voxel = samples[addr];
        let exit = min(edge.x,edge.y);
        if (voxel!=0u) {
            let lo = delta+f32(i32(voxel&255u)-128);
            let hi = delta+f32(i32((voxel>>8u)&255u)-127);
            let front = select(-hi,lo,d.y>0.)*inv_y;
            let back = select(-lo,hi,d.y>0.)*inv_y;
            if (front<=exit && back>=t && front<=limit) {
                let face = select(select(1,0,d.y>0.),side,t>front);
                return vec4f(material(voxel,face),max(t,front));
            }
        }
        if (exit>=limit) { break; }
        t=exit;
        if (edge.x<edge.y) {
            cell.x+=stride.x;
            edge.x+=span.x;
            side=-1;
        } else {
            cell.y+=stride.y;
            edge.y+=span.y;
            side=-2;
        }
    }
    return vec4f(0);
}
fn fog_factor(distance:f32, limits:vec2f) -> f32 {
    if (distance<=limits.x) { return 0.; }
    if (distance>=limits.y) { return 1.; }
    return (distance-limits.x)/(limits.y-limits.x);
}
fn color(hit:vec4f, ray:vec3f, cylinder:f32) -> vec3f {
    let range = fog_factor(hit.a*cylinder, params.fog.zw);
    let environment = fog_factor(hit.a, params.fog.xy);
    // The nearest belt also appears in the main quadtree. Keep its
    // contrast when it changes owners, soften the distant horizon.
    let veil = max(smoothstep(1700.,3400.,abs(ray.y)*hit.a),smoothstep(3584.,7168.,hit.a));
    let haze = .94*veil*(1.-exp(-max(0.,hit.a-650.)*.00053))*params.fog_color.a;
    let air = mix(params.fog_color.rgb, params.sky.rgb, .73*smoothstep(0.,.88,ray.y));
    let lit = hit.rgb * params.details.w;
    let distant = mix(lit,air,max(haze,range*params.fog_color.a));
    return mix(distant,params.fog_color.rgb,environment*params.fog_color.a);
}

@fragment fn fs(f:Out) -> @location(0) vec4f {
    let d = normalize(f.ray);
    let step = select(-1,1,d.y>0.);
    var i = params.base.z+min(step,0);
    let inv_y = 1./max(abs(d.y),.0000001);
    let cylinder = max(length(d.xz),abs(d.y));
    let limit = params.eye.w/cylinder;
    let cap = (params.details.z-params.eye.y)*inv_y;
    let far = select(limit,min(cap,limit),d.y>0.);
    var rgb = vec3f(0);
    var alpha = 0.;
    for (; i>=0 && i<params.base.w; i+=step) {
        let layer = layers[i];
        let delta = f32(bitcast<i32>(layer.z)) - params.eye.y;
        if ((abs(delta)-REACH)*inv_y>far) { break; }
        // Keep the editable near window and its cutouts authoritative.
        if (abs(delta)<120. || (abs(delta)+REACH)*inv_y<800.) { continue; }
        if ((layer.w&131072u)!=0u && step>0) { continue; }
        let hit = trace(i,layer,d,delta,inv_y,far);
        if (hit.a<=800.) { continue; }
        let a = smoothstep(800.,1016.,hit.a*cylinder) * smoothstep(120.,240.,abs(delta));
        rgb += (1.-alpha)*a*color(hit,d,cylinder);
        alpha += (1.-alpha)*a;
        if (alpha>=.9999) { break; }
    }
    if (step>0 && cap<=limit && cap>800. && alpha<1.) {
        rgb += (1.-alpha)*color(vec4f(.125,.125,.125,cap),d,cylinder);
        alpha=1.;
    }
    if (alpha<=.0001) { discard; }
    return frame_stored(vec4f(rgb/alpha,alpha));
}
