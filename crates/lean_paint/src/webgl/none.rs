//! Where there is no way to the graphics processor, there are no contexts.

use super::{Answer, Attributes, Call, Data, Shown, Trouble};

/// A WebGL context. There is none here.
pub enum Context {}

impl Context {
    pub fn new(_width: u32, _height: u32, _has: Attributes, _troubles: &[Trouble]) -> Option<Context> {
        None
    }
    pub fn size(&self) -> (u32, u32) {
        match *self {}
    }
    pub fn is_lost(&self) -> bool {
        match *self {}
    }
    pub fn bytes(&self) -> usize {
        match *self {}
    }
    pub fn call(&mut self, _call: Call, _numbers: &[f64], _data: Data) -> Answer {
        match *self {}
    }
    pub fn is_drawn(&self) -> bool {
        match *self {}
    }
    pub fn show(&mut self) -> Option<Shown> {
        match *self {}
    }
    pub fn painted(&mut self) {
        match *self {}
    }
}
