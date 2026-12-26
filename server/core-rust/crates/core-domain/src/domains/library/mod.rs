//! D26. Ports are scoped to one workspace by the composition root.
use crate::{CoreError, Result, access::{Principal,WorkspaceContext}};
use serde_json::Value;
use std::{future::Future,pin::Pin,borrow::Cow};

pub type Reply<'a,T> = Pin<Box<dyn Future<Output=Result<T>>+Send+'a>>;
pub struct Vector {
    pub model:String,
    pub values:Vec<f32>,
}
/// D27 owns tokenization (including Chinese bigrams), weighted BM25, vector
/// decoding and reranking. Input indices always refer to the authorized pool.
pub trait Retrieval: Send+Sync {
    fn lexical(&self,query:&str, fields:&[(&str,&str)], title_weight:u8)->Vec<usize>;
    fn similarity(&self,query:&Vector, stored:&[u8])->Option<f64>;
    fn embed<'a>(&'a self, texts:&'a [String])->Reply<'a,Option<Vec<Vector>>>;
    fn rerank<'a>(&'a self, query:&'a str, texts:&'a [String])->Reply<'a,Option<Vec<f64>>>;
}
/// D27 source and policy adapter. Material rows have the legacy LibraryMaterial
/// shape. Documents are supplied by D26. Only live, authorized sources may be
/// returned, including nested evidence and any exact message quotations.
pub trait Sources<T>: Send+Sync {
    fn materials<'a>(&'a self,tx:&'a mut T)->Reply<'a,(bool,Vec<Value>)>;
    fn sensitive_words(&self, text:&str)->Vec<String>;
    fn looks_secret(&self,text:&str)->bool;
}
pub trait MemoryWrite<T>:Sources<T>{
    /// Invalidate recalls, document index and any mirrors, within this write.
    fn invalidate<'a>(&'a self,tx:&'a mut T,id:&'a str,deleted:bool)->Reply<'a,()>;
    fn write_memory<'a>(&'a self,tx:&'a mut T,op:&'a str,input:&'a Value)->Reply<'a,Value>;
}
pub fn error(status:u16,message:impl Into<Cow<'static,str>>)->CoreError {
    CoreError::Legacy{status,message:message.into(),code:None}
}
pub fn owner(ctx:&WorkspaceContext,finance:bool)->Result<()>{
    match ctx.principal(){
        Principal::User(id) if id=="local-owner" && !finance=>Ok(()),
        _=>Err(error(403,"此账号没有查看知识库的权限"))
    }
}
pub mod wiki;
pub mod chunks;
