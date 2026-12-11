// Copyright 2026
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

#![forbid(unsafe_code)]

//! LL(1) UI-AI scene graph parser and type checker. Unknown constructs fail.

use std::collections::{BTreeMap, BTreeSet};

use crate::{
    BindingMode, EasingFunction, NodeKind, Property, PropertyKey, PropertyValue,
    ResolvedDocument, SceneNode, Signal, SignalKind, ThemeNamespace, ThemeToken,
};

const MAX_TOKENS: usize = 1_000_000;
const MAX_DEPTH: usize = 256;

#[derive(Clone, Debug, PartialEq)]
enum TokenKind {
    Ident(String), String(String), Number(f32), Color(u32), Dollar(String),
    LBrace, RBrace, LParen, RParen, LBracket, RBracket,
    Colon, Comma, Dot, At, Semicolon, Equal, Eof,
}
#[derive(Clone, Debug, PartialEq)]
struct Token { kind: TokenKind, offset: usize }

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ParseError { pub offset: usize, pub message: String }
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TypeError {
    pub node_id: Option<String>,
    pub property: Option<String>,
    pub message: String,
}
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum FrontendError { Parse(ParseError), Type(TypeError) }

#[derive(Clone, Debug, Default)]
struct TraitDefinition {
    properties: Vec<Property>,
    conditional: Vec<(String, Vec<Property>)>,
}
#[derive(Clone, Debug)]
pub struct ParsedDocument {
    pub document: ResolvedDocument,
    /// Stable source names mapped to their SignalTable indices.
    pub signal_names: BTreeMap<String, u32>,
}

struct Lexer<'a> { source: &'a str, offset: usize, tokens: Vec<Token> }
impl<'a> Lexer<'a> {
    fn new(source: &'a str) -> Self {
        Self { source, offset: 0, tokens: Vec::new() }
    }
    fn peek(&self) -> Option<char> { self.source[self.offset..].chars().next() }
    fn peek2(&self) -> Option<char> { self.source[self.offset..].chars().nth(1) }
    fn advance(&mut self) -> Option<char> {
        let c = self.peek()?;
        self.offset += c.len_utf8();
        Some(c)
    }
    fn skip(&mut self) -> Result<(), ParseError> {
        loop {
            while self.peek().is_some_and(char::is_whitespace) { self.advance(); }
            if self.peek() == Some('/') && self.peek2() == Some('/') {
                while self.peek().is_some_and(|c| c != '\n') { self.advance(); }
                continue;
            }
            if self.peek() == Some('/') && self.peek2() == Some('*') {
                let start = self.offset;
                self.advance(); self.advance();
                let mut closed = false;
                while self.peek().is_some() {
                    if self.peek() == Some('*') && self.peek2() == Some('/') {
                        self.advance(); self.advance(); closed = true; break;
                    }
                    self.advance();
                }
                if !closed { return Err(ParseError { offset: start, message: "unterminated block comment".into() }); }
                continue;
            }
            return Ok(());
        }
    }
    fn string(&mut self, start: usize) -> Result<TokenKind, ParseError> {
        self.advance();
        let mut out = String::new();
        loop {
            match self.advance() {
                Some('"') => return Ok(TokenKind::String(out)),
                Some('\\') => {
                    let c = self.advance().ok_or_else(|| ParseError { offset: start, message: "unterminated escape".into() })?;
                    out.push(match c { 'n'=>'\n', 'r'=>'\r', 't'=>'\t', '"'=>'"', '\\'=>'\\', c=>c });
                }
                Some('\n' | '\r') => return Err(ParseError { offset: start, message: "newline in string".into() }),
                Some(c) => out.push(c),
                None => return Err(ParseError { offset: start, message: "unterminated string".into() }),
            }
        }
    }
    fn number(&mut self, start: usize) -> Result<TokenKind, ParseError> {
        let tail = &self.source[start..];
        let mut end = 0usize;
        let mut chars = tail.char_indices().peekable();
        if matches!(chars.peek().map(|(_, c)| *c), Some('+' | '-')) {
            if let Some((i,c)) = chars.next() { end = i + c.len_utf8(); }
        }
        let mut digit = false;
        while let Some((i,c)) = chars.peek().copied() {
            if !c.is_ascii_digit() { break; }
            digit = true; end = i + c.len_utf8(); chars.next();
        }
        if chars.peek().is_some_and(|(_,c)| *c == '.') {
            if let Some((i,c)) = chars.next() { end = i + c.len_utf8(); }
            while let Some((i,c)) = chars.peek().copied() {
                if !c.is_ascii_digit() { break; }
                digit = true; end = i + c.len_utf8(); chars.next();
            }
        }
        if !digit { return Err(ParseError { offset: start, message: "invalid number".into() }); }
        if chars.peek().is_some_and(|(_,c)| *c == 'e' || *c == 'E') {
            if let Some((i,c)) = chars.next() { end = i + c.len_utf8(); }
            if chars.peek().is_some_and(|(_,c)| *c == '+' || *c == '-') {
                if let Some((i,c)) = chars.next() { end = i + c.len_utf8(); }
            }
            let exp = end;
            while let Some((i,c)) = chars.peek().copied() {
                if !c.is_ascii_digit() { break; }
                end = i + c.len_utf8(); chars.next();
            }
            if exp == end { return Err(ParseError { offset: start, message: "invalid exponent".into() }); }
        }
        self.offset = start + end;
        let value = self.source[start..self.offset].parse::<f32>().map_err(|_| ParseError {
            offset: start, message: "number out of range".into(),
        })?;
        if !value.is_finite() { return Err(ParseError { offset: start, message: "number must be finite".into() }); }
        Ok(TokenKind::Number(value))
    }
    fn ident(&mut self) -> TokenKind {
        let start = self.offset;
        while self.peek().is_some_and(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-' || c == '/') {
            self.advance();
        }
        TokenKind::Ident(self.source[start..self.offset].to_owned())
    }
    fn color(&mut self, start: usize) -> Result<TokenKind, ParseError> {
        self.advance();
        let begin = self.offset;
        while self.peek().is_some_and(|c| c.is_ascii_hexdigit()) { self.advance(); }
        let h = &self.source[begin..self.offset];
        let v = match h.len() {
            3 => {
                let r = u32::from_str_radix(&h[0..1],16).map_err(|_| ParseError{offset:start,message:"bad color".into()})? * 17;
                let g = u32::from_str_radix(&h[1..2],16).map_err(|_| ParseError{offset:start,message:"bad color".into()})? * 17;
                let b = u32::from_str_radix(&h[2..3],16).map_err(|_| ParseError{offset:start,message:"bad color".into()})? * 17;
                (r<<24)|(g<<16)|(b<<8)|255
            }
            6 => (u32::from_str_radix(h,16).map_err(|_| ParseError{offset:start,message:"bad color".into()})?<<8)|255,
            8 => u32::from_str_radix(h,16).map_err(|_| ParseError{offset:start,message:"bad color".into()})?,
            _ => return Err(ParseError { offset:start, message:"color requires 3, 6 or 8 hex digits".into() }),
        };
        Ok(TokenKind::Color(v))
    }
    fn lex(mut self) -> Result<Vec<Token>, ParseError> {
        while self.offset < self.source.len() {
            self.skip()?;
            if self.offset >= self.source.len() { break; }
            if self.tokens.len() >= MAX_TOKENS {
                return Err(ParseError { offset:self.offset, message:"token limit exceeded".into() });
            }
            let at = self.offset;
            let c = self.peek().unwrap();
            let kind = match c {
                '"' => self.string(at)?,
                '#' => self.color(at)?,
                '$' => {
                    self.advance();
                    let begin = self.offset;
                    while self.peek().is_some_and(|x| x.is_ascii_alphanumeric() || x == '_' || x == '-' || x == '.') { self.advance(); }
                    if begin == self.offset { return Err(ParseError { offset:at, message:"expected reference name".into() }); }
                    TokenKind::Dollar(self.source[begin..self.offset].into())
                }
                '{' => {self.advance();TokenKind::LBrace}, '}' => {self.advance();TokenKind::RBrace},
                '(' => {self.advance();TokenKind::LParen}, ')' => {self.advance();TokenKind::RParen},
                '[' => {self.advance();TokenKind::LBracket}, ']' => {self.advance();TokenKind::RBracket},
                ':' => {self.advance();TokenKind::Colon}, ',' => {self.advance();TokenKind::Comma},
                '.' => {self.advance();TokenKind::Dot}, '@' => {self.advance();TokenKind::At},
                ';' => {self.advance();TokenKind::Semicolon}, '=' => {self.advance();TokenKind::Equal},
                '+' | '-' if self.peek2().is_some_and(|x| x.is_ascii_digit()) => self.number(at)?,
                c if c.is_ascii_digit() => self.number(at)?,
                c if c.is_ascii_alphabetic() || c == '_' => self.ident(),
                _ => return Err(ParseError { offset:at, message:format!("unexpected character '{c}'") }),
            };
            self.tokens.push(Token { kind, offset:at });
        }
        self.tokens.push(Token { kind:TokenKind::Eof, offset:self.source.len() });
        Ok(self.tokens)
    }
}

fn parse_length_literal(value:&PropertyValue)->Option<f32>{
    match value{
        PropertyValue::F32(value) if value.is_finite()=>Some(*value),
        PropertyValue::String(value)=>{
            for suffix in ["px","dp","dip","pt"]{
                if let Some(number)=value.trim().strip_suffix(suffix){
                    let parsed=number.trim().parse::<f32>().ok()?;
                    return parsed.is_finite().then_some(parsed);
                }
            }
            None
        }
        _=>None,
    }
}

struct Parser {
    tokens: Vec<Token>, pos: usize,
    signals: Vec<Signal>, signal_names: BTreeMap<String,u32>,
    theme: Vec<ThemeToken>, theme_names: BTreeMap<String,u32>,
    traits: BTreeMap<String,TraitDefinition>,
}
impl Parser {
    fn current(&self) -> &Token { &self.tokens[self.pos] }
    fn advance(&mut self) -> Token {
        let t=self.tokens[self.pos].clone();
        if !matches!(t.kind,TokenKind::Eof) { self.pos+=1; }
        t
    }
    fn fail<T>(&self,msg:impl Into<String>)->Result<T,ParseError>{
        Err(ParseError{offset:self.current().offset,message:msg.into()})
    }
    fn is_ident(&self,s:&str)->bool{matches!(&self.current().kind,TokenKind::Ident(v) if v==s)}
    fn ident(&mut self)->Result<String,ParseError>{
        match self.advance().kind {TokenKind::Ident(v)=>Ok(v),_=>self.fail("expected identifier")}
    }
    fn expect_ident(&mut self,s:&str)->Result<(),ParseError>{
        if self.is_ident(s){self.advance();Ok(())}else{self.fail(format!("expected '{s}'"))}
    }
    fn punct(&mut self,k:TokenKind,name:&str)->Result<(),ParseError>{
        if std::mem::discriminant(&self.current().kind)==std::mem::discriminant(&k){self.advance();Ok(())}
        else{self.fail(format!("expected {name}"))}
    }
    fn maybe_semicolon(&mut self){if matches!(self.current().kind,TokenKind::Semicolon){self.advance();}}

    fn value_string(&self,v:PropertyValue)->String{
        match v {
            PropertyValue::F32(x)=>x.to_string(), PropertyValue::Rgba(x)=>format!("#{x:08x}"),
            PropertyValue::DimPair(a,b)=>format!("[{a}, {b}]"),
            PropertyValue::TokenRef(i)=>format!("$theme-token-{i}"),
            PropertyValue::String(s)=>s,
        }
    }
    fn value(&mut self)->Result<PropertyValue,ParseError>{
        match self.advance().kind {
            TokenKind::String(s)=>Ok(PropertyValue::String(s)),
            TokenKind::Number(n)=>{
                if let TokenKind::Ident(unit)=&self.current().kind {
                    if matches!(unit.as_str(),"px"|"pt"|"rem"|"em"|"vw"|"vh"|"dp"|"fr"){
                        let u=unit.clone();self.advance();return Ok(PropertyValue::String(format!("{n}{u}")));
                    }
                }
                Ok(PropertyValue::F32(n))
            }
            TokenKind::Color(c)=>Ok(PropertyValue::Rgba(c)),
            TokenKind::Ident(s) if s=="true"=>Ok(PropertyValue::F32(1.0)),
            TokenKind::Ident(s) if s=="false"=>Ok(PropertyValue::F32(0.0)),
            TokenKind::Ident(s) if matches!(self.current().kind,TokenKind::LParen)=>{
                self.advance();let mut args=Vec::new();
                while !matches!(self.current().kind,TokenKind::RParen|TokenKind::Eof){
                    args.push(self.value_string(self.value()?));
                    if matches!(self.current().kind,TokenKind::Comma){self.advance();}
                    else if !matches!(self.current().kind,TokenKind::RParen){return self.fail("expected ',' or ')'");}
                }
                self.punct(TokenKind::RParen,"')'")?;
                Ok(PropertyValue::String(format!("{s}({})",args.join(", "))))
            }
            TokenKind::Ident(s)=>Ok(PropertyValue::String(s)),
            TokenKind::Dollar(s)=>{
                let token=s.strip_prefix("theme.").ok_or_else(||ParseError{
                    offset:self.current().offset,message:"signal reference is only valid after a property colon".into()
                })?;
                let index=*self.theme_names.get(token).ok_or_else(||ParseError{
                    offset:self.current().offset,message:format!("unknown theme token '{token}'")
                })?;
                Ok(PropertyValue::TokenRef(index))
            }
            TokenKind::LBracket=>{
                let mut values:Vec<PropertyValue>=Vec::new();
                while !matches!(self.current().kind,TokenKind::RBracket|TokenKind::Eof){
                    values.push(self.value()?);
                    if matches!(self.current().kind,TokenKind::Comma){self.advance();}
                    else if !matches!(self.current().kind,TokenKind::RBracket){return self.fail("expected ',' or ']'");}
                }
                self.punct(TokenKind::RBracket, "']'")?;
                if values.len()==2 {
                    let first=parse_length_literal(&values[0]);
                    let second=parse_length_literal(&values[1]);
                    if let (Some(a),Some(b))=(first,second) {
                        return Ok(PropertyValue::DimPair(a,b));
                    }
                }
                Ok(PropertyValue::String(values.into_iter().map(|value|self.value_string(value)).collect::<Vec<_>>().join(" ")))
            }
            _=>self.fail("unexpected token in property value"),
        }
    }
    fn property(&mut self)->Result<(String,Property),ParseError>{
        let name=self.ident()?;
        self.punct(TokenKind::Colon,"':'")?;
        let key=property_key(&name).ok_or_else(||ParseError{
            offset:self.current().offset,message:format!("unknown property '{name}'")
        })?;
        if let TokenKind::Dollar(signal_name)=self.current().kind.clone(){
            self.advance();
            let index=*self.signal_names.get(&signal_name).ok_or_else(||ParseError{
                offset:self.current().offset,message:format!("unknown signal reference '{signal_name}'")
            })?;
            let s=&self.signals[index as usize];
            let value=match s.kind{
                SignalKind::Bool|SignalKind::F32=>PropertyValue::F32(s.current_value),
                SignalKind::String=>PropertyValue::String(s.string_value.clone().unwrap_or_default()),
            };
            return Ok((name,Property{key,value,binding:BindingMode::Signal(index)}));
        }
        let mut value=self.value()?;
        // A two-item length tuple is the DimPair representation for padding,
        // pin offsets and SVG view boxes. Grid track arrays remain ordered
        // whitespace-separated track expressions.
        if matches!(key,PropertyKey::GridColumns|PropertyKey::GridRows) {
            if let PropertyValue::DimPair(a,b)=&value {
                value=PropertyValue::String(format!("{a}px {b}px"));
            }
        }
        let binding=if matches!(value,PropertyValue::TokenRef(_)){BindingMode::Token}else{BindingMode::Literal};
        Ok((name,Property{key,value,binding}))
    }
    fn properties(&mut self,end:TokenKind)->Result<Vec<Property>,ParseError>{
        let mut result=Vec::new();
        while std::mem::discriminant(&self.current().kind)!=std::mem::discriminant(&end)
            && !matches!(self.current().kind,TokenKind::Eof){
            result.push(self.property()?);
            if matches!(self.current().kind,TokenKind::Comma|TokenKind::Semicolon){self.advance();}
            else if std::mem::discriminant(&self.current().kind)!=std::mem::discriminant(&end){
                return self.fail("expected ',' or end of properties");
            }
        }
        Ok(result)
    }
    fn block(&mut self)->Result<Vec<Property>,ParseError>{
        self.punct(TokenKind::LBrace,"'{'")?;
        let p=self.properties(TokenKind::RBrace)?;
        self.punct(TokenKind::RBrace,"'}'")?;
        Ok(p)
    }
    fn conditions(&mut self)->Result<Vec<(String,Vec<Property>)>,ParseError>{
        let mut out=Vec::new();
        while matches!(self.current().kind,TokenKind::At){
            self.advance();let state=self.ident()?;
            if state=="signal" {
                self.punct(TokenKind::LParen,"'('")?;
                let name=match self.advance().kind {
                    TokenKind::Dollar(name)=>name,
                    _=>return self.fail("expected signal reference in @signal(...)"),
                };
                self.punct(TokenKind::RParen,"')'")?;
                let index=*self.signal_names.get(&name).ok_or_else(||ParseError{
                    offset:self.current().offset,message:format!("unknown signal '{name}'")
                })?;
                if self.signals[index as usize].kind!=SignalKind::Bool {
                    return self.fail("@signal conditions require a bool signal");
                }
                out.push((format!("signal:{name}"),self.block()?));
            } else {
                if !matches!(state.as_str(),"sm"|"md"|"lg"|"xl"|"dark"|"hover"|"focus"|"active"|"disabled"|"invalid"|"checked"){
                    return self.fail(format!("unsupported condition '@{state}'"));
                }
                out.push((state,self.block()?));
            }
        }
        Ok(out)
    }
    fn state(&mut self)->Result<(),ParseError>{
        self.expect_ident("state")?;let name=self.ident()?;
        self.punct(TokenKind::Colon,"':'")?;let ty=self.ident()?;
        self.punct(TokenKind::Equal,"'='")?;let initial=self.value()?;
        let (kind,current,string)=match(ty.as_str(),initial){
            ("bool",PropertyValue::F32(v)) if v==0.0||v==1.0=>(SignalKind::Bool,v,None),
            ("f32",PropertyValue::F32(v))=>(SignalKind::F32,v,None),
            ("string",PropertyValue::String(v))=>(SignalKind::String,0.0,Some(v)),
            _=>return self.fail(format!("invalid initializer for state type '{ty}'")),
        };
        if self.signal_names.contains_key(&name){return self.fail("duplicate state name");}
        let i=self.signals.len() as u32;
        self.signals.push(Signal{kind,easing:EasingFunction::Linear,source_signal:i,params:[0.0;3],current_value:current,string_value:string});
        self.signal_names.insert(name,i);self.maybe_semicolon();Ok(())
    }
    fn animation(&mut self)->Result<(),ParseError>{
        self.expect_ident("anim")?;let name=self.ident()?;
        self.punct(TokenKind::Colon,"':'")?;
        if self.ident()?!="f32"{return self.fail("animation signals must be f32");}
        self.punct(TokenKind::Equal,"'='")?;
        let ease=self.ident()?;self.punct(TokenKind::LParen,"'('")?;
        let mut params=[0.0;3];let mut n=0usize;
        while !matches!(self.current().kind,TokenKind::RParen|TokenKind::Eof){
            match self.value()?{
                PropertyValue::F32(v) if n<3=>{params[n]=v;n+=1;}
                _=>return self.fail("animation parameters must be finite numbers")
            }
            if matches!(self.current().kind,TokenKind::Comma){self.advance();}
            else if !matches!(self.current().kind,TokenKind::RParen){return self.fail("expected ',' or ')'");}
        }
        self.punct(TokenKind::RParen,"')'")?;
        let easing=match ease.as_str(){"spring"=>EasingFunction::Spring,"tween"=>EasingFunction::Tween,_=>return self.fail("unknown animation easing")};
        if self.signal_names.contains_key(&name){return self.fail("duplicate animation name");}
        let i=self.signals.len() as u32;
        self.signals.push(Signal{kind:SignalKind::F32,easing,source_signal:i,params,current_value:0.0,string_value:None});
        self.signal_names.insert(name,i);self.maybe_semicolon();Ok(())
    }
    fn theme(&mut self)->Result<(),ParseError>{
        self.expect_ident("theme")?;self.punct(TokenKind::LBrace,"'{'")?;
        while !matches!(self.current().kind,TokenKind::RBrace|TokenKind::Eof){
            let ns=self.ident()?;self.punct(TokenKind::Dot,"'.'")?;let name=self.ident()?;
            self.punct(TokenKind::Colon,"':'")?;let value=self.value()?;
            let namespace=match ns.as_str(){
                "color"=>ThemeNamespace::Color,"radius"=>ThemeNamespace::Radius,"space"=>ThemeNamespace::Space,
                "size"=>ThemeNamespace::Size,"shadow"=>ThemeNamespace::Shadow,"num"=>ThemeNamespace::Number,
                _=>return self.fail("unknown theme namespace")
            };
            let full=format!("{}.{}",namespace.source_name(),name);
            if self.theme_names.contains_key(&full){return self.fail("duplicate theme token");}
            let i=self.theme.len() as u32;
            self.theme.push(ThemeToken{namespace,name,value});self.theme_names.insert(full,i);
            if matches!(self.current().kind,TokenKind::Comma|TokenKind::Semicolon){self.advance();}
            else if !matches!(self.current().kind,TokenKind::RBrace){return self.fail("expected ';' between theme tokens");}
        }
        self.punct(TokenKind::RBrace,"'}'")?;Ok(())
    }
    fn trait_def(&mut self)->Result<(),ParseError>{
        self.expect_ident("trait")?;let name=self.ident()?;
        if self.traits.contains_key(&name){return self.fail("duplicate trait name");}
        self.punct(TokenKind::LBrace,"'{'")?;
        let mut d=TraitDefinition::default();
        while !matches!(self.current().kind,TokenKind::RBrace|TokenKind::Eof){
            if matches!(self.current().kind,TokenKind::At){d.conditional.extend(self.conditions()?);}
            else{
                d.properties.push(self.property()?.1);
                if matches!(self.current().kind,TokenKind::Comma|TokenKind::Semicolon){self.advance();}
                else if !matches!(self.current().kind,TokenKind::At|TokenKind::RBrace){return self.fail("expected ',' or conditional block");}
            }
        }
        self.punct(TokenKind::RBrace,"'}'")?;self.traits.insert(name,d);Ok(())
    }
    fn apply_condition(&mut self,node:&mut SceneNode,name:&str,mut props:Vec<Property>)->Result<(),ParseError>{
        let signal=if let Some(reference)=name.strip_prefix("signal:") {
            *self.signal_names.get(reference).ok_or_else(||ParseError{
                offset:self.current().offset,message:format!("unknown signal '{reference}'")
            })?
        } else {
            let index=self.signals.len() as u32;
            self.signals.push(Signal{kind:SignalKind::Bool,easing:EasingFunction::Linear,source_signal:index,params:[0.0;3],current_value:0.0,string_value:None});
            index
        };
        for mut p in props.drain(..){
            if matches!(p.key,PropertyKey::NodeId|PropertyKey::TraitUse|PropertyKey::Condition){
                return self.fail("conditional block cannot change node identity, traits or condition metadata");
            }
            p.binding=BindingMode::Signal(signal);node.props.push(p);
        }
        node.props.push(Property{key:PropertyKey::Condition,value:PropertyValue::String(format!("{signal}:{name}")),binding:BindingMode::Literal});
        Ok(())
    }
    fn node(&mut self,depth:usize)->Result<SceneNode,ParseError>{
        if depth>MAX_DEPTH{return self.fail("scene nesting limit exceeded");}
        let primitive=self.ident()?;
        let kind=node_kind(&primitive).ok_or_else(||ParseError{offset:self.current().offset,message:format!("unknown node primitive '{primitive}'")})?;
        self.punct(TokenKind::LParen,"'('")?;
        let props=self.properties(TokenKind::RParen)?;
        self.punct(TokenKind::RParen,"')'")?;
        let mut node=SceneNode::new(kind);let mut uses=Vec::new();
        for mut p in props{
            match p.key{
                PropertyKey::NodeId=>match p.value{PropertyValue::String(v)=>node.id=Some(v),_=>return self.fail("id must be a string")},
                PropertyKey::TraitUse=>match p.value{PropertyValue::String(v)=>uses.extend(v.split(|ch:char| ch==',' || ch.is_whitespace()).filter(|s|!s.is_empty()).map(str::to_owned)),_=>return self.fail("use must be a trait name or list")},
                PropertyKey::Source if kind==NodeKind::Image=>match p.value{PropertyValue::String(v)=>node.payload=Some(v),_=>return self.fail("img src must be a string")},
                PropertyKey::PathData if kind==NodeKind::Path=>match p.value{PropertyValue::String(v)=>node.payload=Some(v),_=>return self.fail("path data must be a string")},
                PropertyKey::TextAs if kind!=NodeKind::Text=>{
                    match &p.value {
                        PropertyValue::String(role) if ["main","nav","header","footer","section","article","aside","list","item"].contains(&role.as_str()) => {
                            p.key=PropertyKey::Role;
                            node.set_property(p);
                        }
                        _=>return self.fail("container 'as' must be a semantic role; text 'as' must be h1..h4, p or label"),
                    }
                }
                PropertyKey::Blend if kind!=NodeKind::Layer=>return self.fail("blend is only valid on layer nodes"),
                PropertyKey::OnClick|PropertyKey::OnHover if kind!=NodeKind::Interact=>return self.fail("on_click/on_hover are only valid on interact nodes"),
                _=>node.set_property(p),
            }
        }
        if let TokenKind::String(text)=self.current().kind.clone(){self.advance();node.payload=Some(text);}
        if kind==NodeKind::Input && !node.props.iter().any(|property|property.key==PropertyKey::InputKind) {
            node.set_property(Property{key:PropertyKey::InputKind,value:PropertyValue::String("text".into()),binding:BindingMode::Literal});
        }
        let conditions=self.conditions()?;
        if matches!(self.current().kind,TokenKind::LBrace){
            self.advance();
            while !matches!(self.current().kind,TokenKind::RBrace|TokenKind::Eof){node.children.push(self.node(depth+1)?);}
            self.punct(TokenKind::RBrace,"'}'")?;
        }
        let mut merged_traits=Vec::new();
        let mut merged_conditions=Vec::new();
        for name in uses{
            let d=self.traits.get(&name).cloned().ok_or_else(||ParseError{
                offset:self.current().offset,message:format!("unknown trait '{name}'")
            })?;
            merged_traits.extend(d.properties);
            merged_conditions.extend(d.conditional);
        }
        // Left-to-right row merge: t1, then t2, then local node values.
        merged_traits.append(&mut node.props);
        let mut merged_map=BTreeMap::new();
        for property in merged_traits { merged_map.insert(property.key,property); }
        node.props=merged_map.into_values().collect();
        for (condition,props) in merged_conditions {
            self.apply_condition(&mut node,&condition,props)?;
        }
        for (condition,props) in conditions{self.apply_condition(&mut node,&condition,props)?;}
        Ok(node)
    }
}

pub fn parse(source:&str)->Result<ParsedDocument,ParseError>{
    let tokens=Lexer::new(source).lex()?;
    let mut p=Parser{tokens,pos:0,signals:Vec::new(),signal_names:BTreeMap::new(),theme:Vec::new(),theme_names:BTreeMap::new(),traits:BTreeMap::new()};
    loop{
        if p.is_ident("state"){p.state()?;}
        else if p.is_ident("anim"){p.animation()?;}
        else if p.is_ident("theme"){p.theme()?;}
        else if p.is_ident("trait"){p.trait_def()?;}
        else{break;}
    }
    let root=p.node(0)?;
    if !matches!(p.current().kind,TokenKind::Eof){return p.fail("unexpected tokens after root node");}
    Ok(ParsedDocument{document:ResolvedDocument{root,theme:p.theme,signals:p.signals},signal_names:p.signal_names})
}

pub fn check(parsed:ParsedDocument)->Result<ResolvedDocument,TypeError>{
    let document=parsed.document;
    document.validate().map_err(|e|TypeError{node_id:None,property:None,message:format!("document invariant failed: {e:?}")})?;
    let mut pending=vec![&document.root];
    while let Some(node)=pending.pop(){check_node(node)?;pending.extend(node.children.iter());}
    Ok(document)
}

pub fn parse_and_check(source:&str)->Result<ResolvedDocument,FrontendError>{
    let parsed=parse(source).map_err(FrontendError::Parse)?;
    check(parsed).map_err(FrontendError::Type)
}

fn check_node(node:&SceneNode)->Result<(),TypeError>{
    let err=|property:Option<String>,message:String|TypeError{node_id:node.id.clone(),property,message};
    let mut seen:BTreeMap<PropertyKey,(usize,usize)>=BTreeMap::new();
    for p in &node.props{
        if p.key != PropertyKey::Condition {
            let counts=seen.entry(p.key).or_insert((0,0));
            match p.binding { BindingMode::Signal(_)=>counts.1+=1, _=>counts.0+=1 }
            if counts.0>1 {
                return Err(err(Some(p.key.source_name().into()),"multiple literal values for the same property".into()));
            }
        }
        let ok=if p.binding==BindingMode::Token {
            matches!(&p.value,PropertyValue::TokenRef(_))
        } else { match p.key{
            PropertyKey::Opacity=>matches!(&p.value,PropertyValue::F32(v) if (0.0..=1.0).contains(v)),
            PropertyKey::Grow|PropertyKey::Shrink|PropertyKey::Scale|PropertyKey::SpacerMin=>matches!(&p.value,PropertyValue::F32(v) if v.is_finite()&&*v>=0.0),
            PropertyKey::Width|PropertyKey::Height|PropertyKey::MinWidth|PropertyKey::MaxWidth|PropertyKey::MinHeight|PropertyKey::MaxHeight|PropertyKey::SpacerMin|
            PropertyKey::Gap|PropertyKey::ColumnGap|PropertyKey::RowGap|PropertyKey::Radius|PropertyKey::FontSize|PropertyKey::Z|
            PropertyKey::TranslateX|PropertyKey::TranslateY|PropertyKey::Rotate|PropertyKey::IntrinsicWidth|PropertyKey::IntrinsicHeight|
            PropertyKey::OffsetX|PropertyKey::OffsetY|PropertyKey::BackdropBlur|PropertyKey::SvgWidth|PropertyKey::SvgHeight|
            PropertyKey::ViewWidth|PropertyKey::ViewHeight=>
                matches!(&p.value,PropertyValue::F32(v) if v.is_finite())||
                matches!(&p.value,PropertyValue::String(v) if ["auto","fit","fill"].contains(&v.as_str()) ||
                    ["px","pt","rem","em","vw","vh","dp","fr"].iter().any(|unit| v.ends_with(unit))),
            PropertyKey::Pad=>matches!(&p.value,PropertyValue::F32(_)|PropertyValue::DimPair(_,_)|PropertyValue::String(_)),
            PropertyKey::Offset|PropertyKey::View=>matches!(&p.value,PropertyValue::DimPair(_,_)|PropertyValue::String(_)),
            PropertyKey::Background|PropertyKey::Color=>matches!(&p.value,PropertyValue::Rgba(_)),
            PropertyKey::Pack=>matches!(&p.value,PropertyValue::String(v) if ["start","center","end","between","around","evenly"].contains(&v.as_str())),
            PropertyKey::Align=>matches!(&p.value,PropertyValue::String(v) if
                ["start","center","end","stretch","baseline"].contains(&v.as_str()) ||
                (node.kind==NodeKind::Stack && ["top_left","top_center","top_right","center_left","center","center_right","bottom_left","bottom_center","bottom_right"].contains(&v.as_str()))),
            PropertyKey::Condition=>matches!(&p.value,PropertyValue::String(_)),
            PropertyKey::GridColumns|PropertyKey::GridRows=>match &p.value {
                PropertyValue::String(_) => true,
                PropertyValue::F32(value) => value.is_finite() && *value >= 1.0 && value.fract() == 0.0,
                _ => false,
            },
            PropertyKey::Display|PropertyKey::TextAs|PropertyKey::Direction|PropertyKey::Role|PropertyKey::Anchor|
            PropertyKey::Fit|PropertyKey::InputKind|PropertyKey::Name|PropertyKey::Placeholder|
            PropertyKey::Alt|PropertyKey::Action|PropertyKey::Border|PropertyKey::Shadow|
            PropertyKey::PathData|PropertyKey::FormMethod|PropertyKey::Blend|
            PropertyKey::OnClick|PropertyKey::OnHover=>
                matches!(&p.value,PropertyValue::String(_)),
            _=>matches!(&p.value,PropertyValue::String(_)|PropertyValue::F32(_)|PropertyValue::Rgba(_)),
        }};
        if !ok{return Err(err(Some(p.key.source_name().into()),format!("value has invalid type for {:?}",p.key)));}
        let string_value=match &p.value{PropertyValue::String(value)=>Some(value.as_str()),_=>None};
        let allowed=match p.key{
            PropertyKey::TextAs=>string_value.is_some_and(|v|["h1","h2","h3","h4","p","label"].contains(&v)),
            PropertyKey::Direction=>string_value.is_some_and(|v|["row","col"].contains(&v)),
            PropertyKey::Anchor=>string_value.is_some_and(|v|["top_left","top_right","bottom_left","bottom_right","center"].contains(&v)),
            PropertyKey::Fit=>string_value.is_some_and(|v|["cover","contain","fill"].contains(&v)),
            PropertyKey::InputKind=>string_value.is_some_and(|v|["text","email","password","number","checkbox"].contains(&v)),
            PropertyKey::FormMethod=>string_value.is_some_and(|v|["get","post"].contains(&v)),
            PropertyKey::Blend=>string_value.is_some_and(|v|["normal","multiply","screen"].contains(&v)),
            PropertyKey::Display=>string_value.is_some_and(|v|["none","block","row","col","flex","grid"].contains(&v)),
            PropertyKey::Display=>string_value.is_some_and(|v|["none","block","row","col","flex","grid"].contains(&v)),
            PropertyKey::Role=>string_value.is_some_and(|v|["main","nav","header","footer","section","article","aside","list","item"].contains(&v)),
            _=>true,
        };
        if !allowed{return Err(err(Some(p.key.source_name().into()),"invalid enum value for typed property".into()));}
    }
    match node.kind{
        NodeKind::Layer|NodeKind::Transform|NodeKind::Clip|NodeKind::Effect|NodeKind::Interact|NodeKind::Pin if node.children.len()!=1=>
            return Err(err(None,"transparent wrapper must have exactly one child".into())),
        NodeKind::Text|NodeKind::Input|NodeKind::Image|NodeKind::Path|NodeKind::Spacer if !node.children.is_empty()=>
            return Err(err(None,"leaf node cannot contain children".into())),
        NodeKind::Image if node.payload.is_none()||!node.props.iter().any(|p|p.key==PropertyKey::Alt)=>
            return Err(err(None,"img requires src and alt".into())),
        NodeKind::Text if node.payload.is_none()=>
            return Err(err(None,"text requires a string payload".into())),
        NodeKind::Path if node.payload.is_none()=>
            return Err(err(None,"path requires d path-data payload".into())),
        NodeKind::Pin if !node.props.iter().any(|p|p.key==PropertyKey::Anchor)=>
            return Err(err(None,"pin requires an anchor".into())),
        NodeKind::Flex=>{
            if let Some(direction)=node.props.iter().find(|p|p.key==PropertyKey::Direction) {
                if !matches!(&direction.value,PropertyValue::String(v) if v=="row"||v=="col") {
                    return Err(err(Some("dir".into()),"flex direction must be row or col".into()));
                }
            }
        }
        NodeKind::Form=>{
            if let Some(method)=node.props.iter().find(|p|p.key==PropertyKey::FormMethod){
                if !matches!(&method.value,PropertyValue::String(v) if v=="get"||v=="post"){
                    return Err(err(Some("method".into()),"form method must be get or post".into()));
                }
            }
        }
        _=>{}
    }
    Ok(())
}

fn property_key(s:&str)->Option<PropertyKey>{
    Some(match s{
        "w"=>PropertyKey::Width,"h"=>PropertyKey::Height,"min_w"=>PropertyKey::MinWidth,"max_w"=>PropertyKey::MaxWidth,
        "min_h"=>PropertyKey::MinHeight,"max_h"=>PropertyKey::MaxHeight,"grow"=>PropertyKey::Grow,"shrink"=>PropertyKey::Shrink,
        "pack"=>PropertyKey::Pack,"align"=>PropertyKey::Align,"gap"=>PropertyKey::Gap,"column_gap"=>PropertyKey::ColumnGap,
        "row_gap"=>PropertyKey::RowGap,"pad"=>PropertyKey::Pad,"bg"=>PropertyKey::Background,"color"=>PropertyKey::Color,
        "radius"=>PropertyKey::Radius,"border"=>PropertyKey::Border,"opacity"=>PropertyKey::Opacity,"z"=>PropertyKey::Z,
        "translate_x"=>PropertyKey::TranslateX,"translate_y"=>PropertyKey::TranslateY,"rotate"=>PropertyKey::Rotate,"scale"=>PropertyKey::Scale,
        "clip"=>PropertyKey::Clip,"size"=>PropertyKey::FontSize,"weight"=>PropertyKey::FontWeight,"text_align"=>PropertyKey::TextAlign,
        "lines"=>PropertyKey::Lines,"action"=>PropertyKey::Action,"disabled"=>PropertyKey::Disabled,"name"=>PropertyKey::Name,
        "kind"=>PropertyKey::InputKind,"placeholder"=>PropertyKey::Placeholder,"required"=>PropertyKey::Required,"alt"=>PropertyKey::Alt,
        "fit"=>PropertyKey::Fit,"svg_w"=>PropertyKey::SvgWidth,"svg_h"=>PropertyKey::SvgHeight,"view_w"=>PropertyKey::ViewWidth,
        "view_h"=>PropertyKey::ViewHeight,"d"=>PropertyKey::PathData,"dir"=>PropertyKey::Direction,"intrinsic_w"=>PropertyKey::IntrinsicWidth,
        "intrinsic_h"=>PropertyKey::IntrinsicHeight,"anchor"=>PropertyKey::Anchor,"offset_x"=>PropertyKey::OffsetX,"offset_y"=>PropertyKey::OffsetY,
        "shadow"=>PropertyKey::Shadow,"id"=>PropertyKey::NodeId,"cols"=>PropertyKey::GridColumns,"rows"=>PropertyKey::GridRows,
        "as"=>PropertyKey::TextAs,"blur_backdrop"=>PropertyKey::BackdropBlur,"method"=>PropertyKey::FormMethod,"use"=>PropertyKey::TraitUse,
        "src"=>PropertyKey::Source,"href"=>PropertyKey::Action,"offset"=>PropertyKey::Offset,"view"=>PropertyKey::View,
        "min"=>PropertyKey::SpacerMin,"blend"=>PropertyKey::Blend,"on_click"=>PropertyKey::OnClick,"on_hover"=>PropertyKey::OnHover,
        "display"=>PropertyKey::Display,
        _=>return None,
    })
}
fn node_kind(s:&str)->Option<NodeKind>{
    Some(match s{
        "box"=>NodeKind::Box,"row"=>NodeKind::Row,"col"=>NodeKind::Col,"flex"=>NodeKind::Flex,"grid"=>NodeKind::Grid,
        "stack"=>NodeKind::Stack,"pin"=>NodeKind::Pin,"layer"=>NodeKind::Layer,"transform"=>NodeKind::Transform,
        "clip"=>NodeKind::Clip,"effect"=>NodeKind::Effect,"interact"=>NodeKind::Interact,"text"=>NodeKind::Text,
        "rich"=>NodeKind::Rich,"prose"=>NodeKind::Prose,"btn"=>NodeKind::Button,"input"=>NodeKind::Input,
        "img"=>NodeKind::Image,"vector"=>NodeKind::Vector,"path"=>NodeKind::Path,"spacer"=>NodeKind::Spacer,
        "form"=>NodeKind::Form,"link"=>NodeKind::Link,"run"=>NodeKind::Run,
        _=>return None,
    })
}

#[cfg(test)]
mod tests{
    use super::*;
    #[test]
    fn parses_state_theme_traits_and_nested_nodes(){
        let src=r#"
            state expanded: bool = false
            theme { color.primary: #336699; space.card: 8px; }
            trait Surface { bg: $theme.color.primary; pad: $theme.space.card; }
            col(id: "root", gap: 8px) {
                row(id: "header", use: [Surface]) {
                    text(size: 16px) "Title"
                }
                box(id: "drawer") @hover { opacity: 0.5 } {}
            }
        "#;
        let parsed=parse(src).expect("parse");
        let doc=check(parsed).expect("typecheck");
        assert_eq!(doc.signals.len(),2);
        assert_eq!(doc.theme.len(),2);
        assert_eq!(doc.root.children.len(),2);
    }
    #[test]
    fn rejects_unknown_property_and_invalid_opacity(){
        assert!(parse_and_check(r#"box(margin: 4px) {}"#).is_err());
        assert!(parse_and_check(r#"box(opacity: 2.0) {}"#).is_err());
    }
    #[test]
    fn rejects_duplicate_ids_and_unsupported_conditions(){
        assert!(parse_and_check(r#"col(id: "x") { box(id: "x") {} }"#).is_err());
        assert!(parse_and_check(r#"box() @unknown { opacity: 0.5 } {}"#).is_err());
    }
    #[test]
    fn as_property_is_typed_by_node_kind_and_interactions_are_scoped(){
        let doc=parse_and_check(r#"
            col(as: main) {
                text(as: h1) "Title"
                layer(blend: multiply) { box() {} }
                interact(on_click: "save", on_hover: "preview") {
                    btn(action: "save") "Save"
                }
            }
        "#).expect("typecheck");
        assert!(doc.root.props.iter().any(|property|property.key==PropertyKey::Role));
        assert_eq!(doc.root.children[0].props.iter().find(|p|p.key==PropertyKey::TextAs)
            .map(|p|p.value.clone()),Some(PropertyValue::String("h1".into())));
        assert!(parse_and_check(r#"col(as: h1) {}"#).is_err());
        assert!(parse_and_check(r#"box(on_click: "save") {}"#).is_err());
    }

    #[test]
    fn canonical_source_roundtrips_pseudo_and_existing_signal_conditions(){
        let doc=parse_and_check(r#"
            state menu_open: bool = false
            col(id: "menu") {
                box(opacity: 1.0) @hover { opacity: 0.6 } @signal($menu_open) { opacity: 0.3 } {}
            }
        "#).expect("parse");
        let source=doc.format_canonical_source();
        assert!(source.contains("@signal($signal_0)"));
        assert!(source.contains("condition: hover"));
        let reparsed=parse_and_check(&source).expect("roundtrip");
        assert_eq!(reparsed.root.children.len(),1);
    }

    #[test]
    fn trait_merge_is_left_to_right_and_state_variants_coexist(){
        let doc=parse_and_check(r#"
            trait First { opacity: 0.2; }
            trait Second { opacity: 0.4; }
            box(use: [First, Second], opacity: 0.8) @hover { opacity: 0.5 } @focus { opacity: 0.6 } {}
        "#).expect("typecheck");
        let props:Vec<_>=doc.root.props.iter().filter(|p|p.key==PropertyKey::Opacity).collect();
        assert_eq!(props.len(),3);
        assert!(props.iter().any(|p|p.value==PropertyValue::F32(0.8) && p.binding==BindingMode::Literal));
        assert_eq!(doc.signals.len(),2);
    }

    #[test]
    fn spacer_minimum_is_a_typed_dimension(){
        let doc=parse_and_check(r#"row(w: 120px) { spacer(grow: 1, min: 12px) {} }"#).expect("typecheck");
        let spacer=&doc.root.children[0];
        assert!(spacer.props.iter().any(|property|
            property.key==PropertyKey::SpacerMin && property.value==PropertyValue::String("12px".into())));
    }

    #[test]
    fn parses_equal_fraction_grid_and_nine_way_stack_alignment(){
        assert!(parse_and_check(r#"grid(cols: 2, rows: 2, column_gap: 8px) { box() {} }"#).is_ok());
        assert!(parse_and_check(r#"stack(align: top_left) { box() {} }"#).is_ok());
    }

    #[test]
    fn tuple_values_are_typed_for_pin_and_vector_nodes(){
        let doc=parse_and_check(r#"
            stack(align: center) {
                pin(anchor: top_left, offset: [8px, 12px]) {
                    vector(w: 24px, h: 24px, view: [0, 0]) {
                        path(d: "M0 0 L24 24")
                    }
                }
            }
        "#).expect("typecheck");
        let pin=&doc.root.children[0];
        assert!(pin.props.iter().any(|property|
            property.key==PropertyKey::Offset && property.value==PropertyValue::DimPair(8.0,12.0)));
        assert!(parse_and_check(r#"grid(cols: [100px, 200px]) { box() {} }"#).is_ok());
    }

    #[test]
    fn animation_and_state_references_are_typed(){
        let doc=parse_and_check(r#"
            state active: bool = true
            anim progress: f32 = spring(160, 20, 1)
            box(opacity: $progress) {}
        "#).expect("typecheck");
        assert_eq!(doc.signals.len(),2);
        assert_eq!(doc.signals[0].current_value,1.0);
    }
}
