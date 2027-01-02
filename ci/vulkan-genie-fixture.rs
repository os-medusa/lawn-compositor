// SPDX-License-Identifier: BSD-3-Clause
// Independent fixture links the exact pinned Toolkit and original Genie model.
#![allow(dead_code)]
#[path="../src/scene/genie.rs"]
mod genie;
use lawn_toolkit::base::geometry::RectF;
fn main(){
 let setup=genie::GenieSetup{frame:RectF::new(3.,2.,22.,14.),drawn:RectF::new(3.,2.,22.,14.),
 icon:RectF::new(18.,20.,4.,3.),screen:RectF::new(0.,0.,32.,24.),dock:RectF::new(0.,20.,32.,4.),
 duration_ms:490.,grid_resolution:4.,..Default::default()};
 let frame=genie::genie_frame(&setup,250.);
 println!("{} {}",frame.columns,frame.rows);
 if let Some(c)=frame.clip{println!("1 {} {} {} {}",c.x(),c.y(),c.width(),c.height());}
 else{println!("0 0 0 0 0");}
 for p in frame.points{println!("{} {}",p.x,p.y);}
}
