//! Las dos máquinas del protocolo (D14.5): `RolDispositivo` (Navius) y
//! `RolDisenador` (Route Designer).
//!
//! Por qué existen: cada extremo tenía su propia máquina, y la duplicación
//! permitió que cada lado creyera cosas distintas del mismo protocolo (D14).
//! Aquí no hay Qt, ni sockets, ni relojes, ni ficheros: entra un `Mensaje` y
//! salen los mensajes que hay que emitir y los sucesos que la interfaz pinta.
//! El `ahora` y el almacén los presta quien llama, así que las pruebas pueden
//! congelar el tiempo y poner un almacén en memoria.

use super::clave::{
    azar, b64, canon_autenticacion, clave32_desde_b64, huella_de_clave, ParClaves,
};
use super::mensajes::{
    AuthChallenge, AuthResponde, ErrorCtl, EstadoDispositivo, Hello, PairBegin, PairOk,
    PairRechazado, SessionEnd,
};
use super::pares::AlmacenPares;
use super::{sha256_hex, CodigoError, Mensaje, Motivo};

/// Versión del canal que hablan los dos extremos (cabecera `"1.0"`, D11).
pub const VERSION_CANAL: &str = "1.0";

/// Lo que le toca hacer al transporte después de procesar un mensaje.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Suceso {
    /// Sesión abierta con un diseñador concreto (el teléfono la pinta en
    /// pantalla y el diseñador la marca como conectada).
    SesionAbierta { sesion_id: String, huella: String },
    /// La sesión se acabó (motivo para la interfaz, en español).
    SesionCerrada { motivo: String },
    /// Se emparejó un par nuevo: hay que persistir el almacén (D14.2).
    ParEmparejado { huella: String, nombre: String },
    /// Un par conocido se reconectó por reto-firma, sin PIN (§2.4).
    Reconectado { huella: String, nombre: String },
    /// Rechazo: se anota en el registro de rechazos y se muestra.
    Rechazo { motivo: Motivo, detalle: String },
    /// Aviso para la consola/etiqueta, sin más consecuencias.
    Aviso { texto: String },
}

#[derive(Debug, Default)]
pub struct Salida {
    pub mensajes: Vec<Mensaje>,
    pub sucesos: Vec<Suceso>,
    /// Cortar la conexión tras emitir (`protocolo`, `version_no_soportada`,
    /// `revocado`, …). El extremo dueño del socket decide cómo.
    pub cerrar: bool,
}

impl Salida {
    fn msg(mut self, m: Mensaje) -> Self {
        self.mensajes.push(m);
        self
    }
    fn con(mut self, s: Suceso) -> Self {
        self.sucesos.push(s);
        self
    }
    fn cerrar(mut self) -> Self {
        self.cerrar = true;
        self
    }
}

/// El error canónico de protocolo: corta la conexión (nadie sabe ya dónde está
/// el límite de lo que se puede decir).
fn error_protocolo(razon: &str) -> Mensaje {
    Mensaje::Error(ErrorCtl {
        code: CodigoError::protocolo,
        mensaje: razon.to_string(),
        que_hacer: "revisar la versión del canal".into(),
        sesion_en_curso: None,
    })
}

fn id_sesion(nonce: &str, huella: &str, ahora: i64) -> String {
    sha256_hex(format!("{nonce}|{huella}|{ahora}").as_bytes())[..16].to_string()
}

// ══════════════════════════════════════════════════════════════════════════
// Estado común de la conexión
// ══════════════════════════════════════════════════════════════════════════

#[derive(Debug, Clone, Default, PartialEq, Eq)]
enum Fase {
    /// Conexión abierta, falta el saludo.
    #[default]
    Inicio,
    /// Saludados; a la espera de `pair_begin` (o de que el humano abra el PIN).
    Saludado,
    /// Se emitió `auth_challenge` con este nonce; se espera `auth_responde` de
    /// la huella indicada. El nonce se guarda porque es LO que hay que verificar.
    Reto { nonce: String, huella: String },
    /// Sesión autenticada.
    Sesion { sesion_id: String, huella: String },
}

/// Contexto compartido del dispositivo: lo que es igual para todas las
/// conexiones (claves propias, pares, ventana de PIN, sesión en curso).
pub struct CtxDispositivo<'a> {
    pub claves: &'a ParClaves,
    pub pares: &'a mut AlmacenPares,
    /// Nombre que se muestra al diseñador.
    pub nombre: &'a str,
    pub version_navius: &'a str,
    /// Epoch s (lo pone el transporte: `SystemTime` o el reloj monotónico).
    pub ahora: i64,
    /// `(PIN, caduca_en_s)`. Dueña: la interfaz del teléfono. Un intento la
    /// consume, acierto o error (D9).
    pub ventana_pin: &'a mut Option<(String, i64)>,
    /// Sesión en curso `(id, huella del diseñador)`: solo una (AC3).
    pub sesion: &'a mut Option<(String, String)>,
}

// ══════════════════════════════════════════════════════════════════════════
// Rol del dispositivo (Navius)
// ══════════════════════════════════════════════════════════════════════════

/// Máquina de una conexión entrante del teléfono.
#[derive(Debug, Default)]
pub struct RolDispositivo {
    fase: Fase,
    /// Nombre declarado en el último `pair_begin` (para avisos).
    nombre_par: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum VeredictoPin {
    Ok,
    SinVentana,
    Caducado,
    Malo,
}

impl RolDispositivo {
    pub fn nuevo() -> Self {
        Self::default()
    }

    pub fn sesion(&self) -> Option<&str> {
        match &self.fase {
            Fase::Sesion { sesion_id, .. } => Some(sesion_id),
            _ => None,
        }
    }

    pub fn huella(&self) -> Option<&str> {
        match &self.fase {
            Fase::Sesion { huella, .. } | Fase::Reto { huella, .. } => Some(huella),
            _ => None,
        }
    }

    /// Nonce nuevo (32 bytes, `/dev/urandom`) y reto fuera. También lo pide el
    /// diseño cuando la huella ya es conocida (D14.4).
    fn emitir_reto(&mut self, ctx: &CtxDispositivo<'_>, huella: &str) -> Salida {
        let mut n = [0u8; 32];
        azar(&mut n);
        let nonce = b64(&n);
        let firma = ctx.claves.firmar(&canon_autenticacion(
            &ctx.claves.huella(),
            huella,
            &nonce,
        ));
        self.fase = Fase::Reto {
            nonce,
            huella: huella.to_string(),
        };
        Salida::new().msg(Mensaje::AuthChallenge(AuthChallenge {
            nonce: self.nonce_actual().to_string(),
            huella_dispositivo: ctx.claves.huella(),
            firma_dispositivo: firma,
        }))
    }

    fn nonce_actual(&self) -> &str {
        match &self.fase {
            Fase::Reto { nonce, .. } => nonce,
            _ => "",
        }
    }

    /// Construye el `estado` que pide el diseñador. Con `autenticado` false se
    /// retienen los campos que delatan el momento en que el humano está
    /// emparejando (`pin_vigente_s`): la forma del mensaje no cambia, los
    /// valores se quedan en reposo.
    pub fn estado(&self, ctx: &CtxDispositivo<'_>, autenticado: bool) -> EstadoDispositivo {
        let pin_s = match &ctx.ventana_pin {
            Some((_, caduca)) if autenticado => (*caduca - ctx.ahora).max(0) as u32,
            _ => 0,
        };
        EstadoDispositivo {
            escuchando: true,
            pin_vigente_s: pin_s,
            emparejados: ctx.pares.pares.len(),
            sesion_id: ctx.sesion.as_ref().map(|(id, _)| id.clone()),
            version_navius: ctx.version_navius.to_string(),
            huella_dispositivo: ctx.claves.huella(),
        }
    }

    /// Punto de entrada: un mensaje recibido en esta conexión.
    pub fn tratar(&mut self, msg: Mensaje, ctx: &mut CtxDispositivo<'_>) -> Salida {
        match msg {
            Mensaje::Hello(h) => self.on_hello(h, ctx),
            Mensaje::PairBegin(p) => self.on_pair_begin(p, ctx),
            Mensaje::AuthResponde(r) => self.on_auth_responde(r, ctx),
            Mensaje::EstadoReq => {
                // Lo que se contesta depende de si QUIEN pregunta está
                // autentificado: `pin_vigente_s` le diría a cualquiera que hay
                // una ventana de emparejamiento abierta ahora mismo y cuántos
                // segundos le quedan, que es justo la señal que necesita quien
                // quiera aprovecharla. Ver D16.
                let est = self.estado(ctx, self.sesion().is_some());
                Salida::new().msg(Mensaje::Estado(est))
            }
            Mensaje::SessionEnd(f) => {
                let id_local = match &self.fase {
                    Fase::Sesion { sesion_id, .. } => Some(sesion_id.clone()),
                    _ => None,
                };
                let era_dueno = id_local.as_deref() == Some(f.sesion_id.as_str());
                if era_dueno {
                    // Sólo se libera la sesión global si es ESTA la que se va:
                    // si no, estaríamos echando a otro que entró después.
                    let misma = ctx.sesion.as_ref().map(|(i, _)| i == &f.sesion_id).unwrap_or(false);
                    if misma {
                        ctx.sesion.take();
                    }
                    self.fase = Fase::Saludado;
                    let motivo = if f.motivo.is_empty() {
                        "el diseñador cerró".into()
                    } else {
                        f.motivo.clone()
                    };
                    return Salida::new().con(Suceso::SesionCerrada { motivo }).cerrar();
                }
                Salida::new()
                    .con(Suceso::Aviso {
                        texto: format!("session_end de una sesión que ya no era esta ({})", f.sesion_id),
                    })
                    .cerrar()
            }
            Mensaje::Error(e) => Salida::new().con(Suceso::Aviso {
                texto: format!("error del diseñador: {}", e.mensaje),
            }),
            otro => {
                let q = format!("mensaje fuera de secuencia ({otro:?})");
                Salida::new()
                    .con(Suceso::Rechazo {
                        motivo: Motivo::Protocolo,
                        detalle: q.clone(),
                    })
                    .msg(error_protocolo(&q))
                    .cerrar()
            }
        }
    }

    fn on_hello(&mut self, h: Hello, ctx: &mut CtxDispositivo<'_>) -> Salida {
        // Un `hello` por conexión. Repetirlo lanza un reto nuevo, y cada reto
        // cuesta un `urandom`, una firma ed25519 y un cuadro: sin esta guarda,
        // cualquiera de la LAN hace firmar a este teléfono a su antojo.
        if !matches!(self.fase, Fase::Inicio | Fase::Saludado) {
            return Salida::new();
        }
        if h.canal_version != VERSION_CANAL {
            return Salida::new()
                .con(Suceso::Rechazo {
                    motivo: Motivo::VersionNoSoportada,
                    detalle: h.canal_version.clone(),
                })
                .msg(Mensaje::Error(ErrorCtl {
                    code: CodigoError::version_no_soportada,
                    mensaje: format!(
                        "el diseñador declara canal {} y este Navius habla {VERSION_CANAL}",
                        h.canal_version
                    ),
                    que_hacer: "actualizar el diseñador o Navius".into(),
                    sesion_en_curso: None,
                }))
                .cerrar();
        }
        self.fase = Fase::Saludado;
        self.nombre_par = Some(h.dispositivo_id.clone());
        // D14.4: si la huella declarada ya está emparejada y tenemos su clave,
        // se autentica a secas — sin PIN. La declaración no autentifica nada;
        // lo hace la firma que se pide a continuación.
        let huella = h.huella_disenador.trim().to_ascii_lowercase();
        if !huella.is_empty() {
            if let Some(par) = ctx.pares.conocer(&huella) {
                if !par.clave_pub.is_empty() {
                    let nombre = par.nombre.clone();
                    let mut s = self.emitir_reto(ctx, &huella);
                    s.sucesos.push(Suceso::Reconectado { huella, nombre });
                    return s;
                }
                // Par guardado antes de D14.2: sin clave pública no hay forma
                // de verificar la firma. Se exige emparejar de nuevo.
                return Salida::new()
                    .con(Suceso::Rechazo {
                        motivo: Motivo::ParAnticuado,
                        detalle: huella,
                    })
                    .msg(Mensaje::Error(ErrorCtl {
                        code: CodigoError::not_paired,
                        mensaje: "el par guardado no tiene clave pública; empareja otra vez".into(),
                        que_hacer: "emparejar de nuevo".into(),
                        sesion_en_curso: None,
                    }));
            }
        }
        Salida::new()
    }

    fn on_pair_begin(&mut self, p: PairBegin, ctx: &mut CtxDispositivo<'_>) -> Salida {
        // Antes de tocar la ventana: un cuadro que no trae una clave pública
        // descifrable y coherente con la huella que declara no puede emparejar
        // a nadie, así que no debe costarle al humano el único intento de la
        // ventana (D9). Sin esta comprobación primero, un anónimo de la LAN
        // quemaba la ventana del emparejamiento legítimo con un solo cuadro.
        let declarada = p.huella_pub.trim().to_ascii_lowercase();
        match clave32_desde_b64(&p.clave_pub) {
            Some(k) if huella_de_clave(&k) == declarada => {}
            _ => {
                return Salida::new()
                    .con(Suceso::Rechazo {
                        motivo: Motivo::Protocolo,
                        detalle: if declarada.is_empty() {
                            "pair_begin sin huella pública".to_string()
                        } else {
                            "la clave pública no corresponde a la huella declarada".to_string()
                        },
                    })
                    .msg(error_protocolo(
                        "pair_begin: la clave pública no corresponde a la huella",
                    ))
                    .cerrar();
            }
        };
        // D9: la ventana se consume con el intento, acierte o falle.
        let veredicto = match ctx.ventana_pin.take() {
            None => VeredictoPin::SinVentana,
            Some((_, caduca)) if ctx.ahora >= caduca => VeredictoPin::Caducado,
            Some((pin, _)) => {
                if pin == p.pin.trim() {
                    VeredictoPin::Ok
                } else {
                    VeredictoPin::Malo
                }
            }
        };
        let (rechazo, codigo, texto) = match veredicto {
            VeredictoPin::SinVentana => (Motivo::PinNoVigente, CodigoError::pin_no_vigente, "no hay ventana de emparejamiento abierta"),
            VeredictoPin::Caducado => (Motivo::PinCaducado, CodigoError::pin_no_vigente, "el PIN caducó; pida uno nuevo"),
            VeredictoPin::Malo => (Motivo::PinMalo, CodigoError::pin_malo, "el PIN no coincide; la ventana quedó cerrada"),
            VeredictoPin::Ok => {
                // El PIN abrió la puerta; la clave se fija ahora (D14.2) — ya
                // comprobada arriba contra la huella declarada.
                let ahora = ctx.ahora;
                ctx.pares
                    .dar_alta(&p.nombre, &declarada, &p.clave_pub, ahora);
                if let Some((id, _)) = ctx.sesion.as_ref() {
                    let id = id.clone();
                    // Ocupado: el par nuevo queda emparejado, pero la
                    // sesión la tiene otro (AC3).
                    return Salida::new()
                        .con(Suceso::ParEmparejado {
                            huella: declarada,
                            nombre: p.nombre.clone(),
                        })
                        .msg(Mensaje::PairOk(PairOk {
                            huella_dispositivo: ctx.claves.huella(),
                            nombre_dispositivo: ctx.nombre.to_string(),
                            clave_pub: ctx.claves.clave_pub_b64(),
                        }))
                        .msg(Mensaje::Error(ErrorCtl {
                            code: CodigoError::busy,
                            mensaje: "ya hay una sesión abierta".into(),
                            que_hacer: "esperar a que termine".into(),
                            sesion_en_curso: Some(id),
                        }))
                        .cerrar();
                }
                let mut s = Salida::new()
                    .con(Suceso::ParEmparejado {
                        huella: declarada.clone(),
                        nombre: p.nombre.clone(),
                    })
                    .msg(Mensaje::PairOk(PairOk {
                        huella_dispositivo: ctx.claves.huella(),
                        nombre_dispositivo: ctx.nombre.to_string(),
                        clave_pub: ctx.claves.clave_pub_b64(),
                    }));
                let r = self.emitir_reto(ctx, &declarada);
                s.mensajes.extend(r.mensajes);
                s.sucesos.extend(r.sucesos);
                return s;
            }
        };
        Salida::new()
            .con(Suceso::Rechazo {
                motivo: rechazo,
                detalle: p.nombre.clone(),
            })
            .msg(Mensaje::PairRechazado(PairRechazado {
                codigo,
                mensaje: texto.to_string(),
            }))
    }

    fn on_auth_responde(&mut self, r: AuthResponde, ctx: &mut CtxDispositivo<'_>) -> Salida {
        let (nonce, huella_esperada) = match &self.fase {
            Fase::Reto { nonce, huella } => (nonce.clone(), huella.clone()),
            _ => {
                let q = "auth_responde fuera de secuencia".to_string();
                return Salida::new()
                    .con(Suceso::Rechazo {
                        motivo: Motivo::Protocolo,
                        detalle: q.clone(),
                    })
                    .msg(error_protocolo(&q))
                    .cerrar();
            }
        };
        let reclamada = r.huella.trim().to_ascii_lowercase();
        let par = ctx.pares.conocer(&reclamada).map(|p| p.clave_pub.clone());
        let ahora = ctx.ahora;
        let clave = match par.as_deref().and_then(clave32_desde_b64) {
            Some(k) => k,
            None => {
                // Que alguien pretenda una huella que no tenemos es `not_paired`,
                // y se anota: es exactamente lo que haría un atacante reenviando
                // la firma de otro.
                return Salida::new()
                    .con(Suceso::Rechazo {
                        motivo: Motivo::NotPaired,
                        detalle: reclamada,
                    })
                    .msg(Mensaje::Error(ErrorCtl {
                        code: CodigoError::not_paired,
                        mensaje: "ese diseñador no está emparejado con este teléfono".into(),
                        que_hacer: "emparejar desde el diseñador".into(),
                        sesion_en_curso: None,
                    }))
                    .cerrar();
            }
        };
        if reclamada != huella_esperada {
            return Salida::new()
                .con(Suceso::Rechazo {
                    motivo: Motivo::Protocolo,
                    detalle: format!("retaban {huella_esperada}, respondió {reclamada}"),
                })
                .msg(error_protocolo("la huella de la respuesta no es la retada"))
                .cerrar();
        }
        let canon = canon_autenticacion(&ctx.claves.huella(), &reclamada, &nonce);
        if !super::clave::verificar(&clave, &canon, &r.firma) {
            return Salida::new()
                .con(Suceso::Rechazo {
                    motivo: Motivo::FirmaInvalida,
                    detalle: reclamada,
                })
                .msg(Mensaje::Error(ErrorCtl {
                    code: CodigoError::firma_invalida,
                    mensaje: "la firma del reto no verifica".into(),
                    que_hacer: "comprobar la clave del diseñador".into(),
                    sesion_en_curso: None,
                }))
                .cerrar();
        }
        // Autenticado. AC3: una sola sesión a la vez — para cualquier segunda
        // conexión, aunque sea el mismo diseñador con la misma clave. Permitir
        // la segunda dejaría dos `Fase::Sesion` vivas y una sola
        // `sesion_conexion` en el shim: la revocación cortaría una y la otra
        // se quedaría abierta creyéndose la dueña.
        if let Some((id_en_curso, _dueno)) = ctx.sesion.as_ref() {
            return Salida::new().msg(Mensaje::Error(ErrorCtl {
                code: CodigoError::busy,
                mensaje: "ya hay otra sesión abierta".into(),
                que_hacer: "esperar a que termine".into(),
                sesion_en_curso: Some(id_en_curso.clone()),
            }));
        }
        let id = id_sesion(&nonce, &reclamada, ahora);
        *ctx.sesion = Some((id.clone(), reclamada.clone()));
        self.fase = Fase::Sesion {
            sesion_id: id.clone(),
            huella: reclamada.clone(),
        };
        // La última vez que se usó este par, para la lista de la UI.
        ctx.pares.usar(&reclamada, ahora);
        Salida::new().con(Suceso::SesionAbierta {
            sesion_id: id,
            huella: reclamada,
        })
    }

    /// El teléfono revocó el par (o apagó la puerta): corta ya (AC4).
    pub fn cortar(&mut self, ctx: &mut CtxDispositivo<'_>, motivo: &str) -> Salida {
        let id = match &self.fase {
            Fase::Sesion { sesion_id, .. } => Some(sesion_id.clone()),
            _ => None,
        };
        self.fase = Fase::Saludado;
        match id {
            Some(id) => {
                if ctx.sesion.as_ref().map(|(i, _)| *i == id).unwrap_or(false) {
                    ctx.sesion.take();
                }
                Salida::new()
                    .msg(Mensaje::SessionEnd(SessionEnd {
                        sesion_id: id,
                        motivo: motivo.to_string(),
                    }))
                    .con(Suceso::SesionCerrada {
                        motivo: motivo.to_string(),
                    })
                    .cerrar()
            }
            None => Salida::new(),
        }
    }

    /// El diseñador desapareció (socket cerrado).
    pub fn conexion_cerrada(&mut self, ctx: &mut CtxDispositivo<'_>) -> Option<String> {
        match &self.fase {
            Fase::Sesion { sesion_id, huella } => {
                if ctx.sesion.as_ref().map(|(i, _)| i == sesion_id).unwrap_or(false) {
                    ctx.sesion.take();
                }
                let h = huella.clone();
                self.fase = Fase::Inicio;
                Some(h)
            }
            _ => {
                self.fase = Fase::Inicio;
                None
            }
        }
    }
}

/// Contexto del diseñador: una sola conexión a la vez con un dispositivo.
pub struct CtxDisenador<'a> {
    pub claves: &'a ParClaves,
    /// Dispositivos emparejados por este diseñador (mismo almacén, otro rol).
    pub pares: &'a mut AlmacenPares,
    pub nombre: &'a str,
    pub version: &'a str,
    pub ahora: i64,
}

#[derive(Debug, Default)]
pub struct RolDisenador {
    fase: Fase,
    /// Nombre y versión que declaró el dispositivo (para la etiqueta).
    pub nombre_dispositivo: String,
    pub version_dispositivo: String,
    /// Qué esperábamos de la conexión en curso.
    esperando_pin: bool,
}

impl RolDisenador {
    pub fn nuevo() -> Self {
        Self::default()
    }

    pub fn sesion(&self) -> Option<&str> {
        match &self.fase {
            Fase::Sesion { sesion_id, .. } => Some(sesion_id),
            _ => None,
        }
    }

    /// Saludo para abrir la conexión (D14.4: lleva nuestra huella).
    pub fn hello(&self, ctx: &CtxDisenador<'_>) -> Hello {
        Hello {
            canal_version: VERSION_CANAL.into(),
            producto: "route-designer".into(),
            version: ctx.version.to_string(),
            dispositivo_id: ctx.nombre.to_string(),
            ts: ctx.ahora * 1000,
            huella_disenador: ctx.claves.huella(),
        }
    }

    /// `pair_begin` con el PIN tecleado (D14.2: llevamos la clave pública).
    pub fn pair_begin(&mut self, ctx: &CtxDisenador<'_>, pin: &str) -> PairBegin {
        self.esperando_pin = true;
        PairBegin {
            nombre: ctx.nombre.to_string(),
            huella_pub: ctx.claves.huella(),
            pin: pin.trim().to_string(),
            clave_pub: ctx.claves.clave_pub_b64(),
        }
    }

    /// Aviso de que cerramos la sesión (el dueño del socket manda el cuadro).
    pub fn sesion_end(&self) -> Option<Mensaje> {
        match &self.fase {
            Fase::Sesion { sesion_id, .. } => Some(Mensaje::SessionEnd(SessionEnd {
                sesion_id: sesion_id.clone(),
                motivo: "disenador".into(),
            })),
            _ => None,
        }
    }

    pub fn tratar(&mut self, msg: Mensaje, ctx: &mut CtxDisenador<'_>) -> Salida {
        match msg {
            Mensaje::Hello(h) => {
                self.version_dispositivo = h.version.clone();
                self.nombre_dispositivo = h.dispositivo_id.clone();
                let compatible = h.canal_version == VERSION_CANAL;
                let texto = if compatible {
                    format!("conectado con {} (Navius {})", h.dispositivo_id, h.version)
                } else {
                    format!(
                        "el dispositivo habla canal {} y este diseñador {VERSION_CANAL}",
                        h.canal_version
                    )
                };
                Salida::new().con(Suceso::Aviso { texto })
            }
            Mensaje::PairOk(ok) => {
                let huella = ok.huella_dispositivo.trim().to_ascii_lowercase();
                match clave32_desde_b64(&ok.clave_pub) {
                    Some(k) if huella_de_clave(&k) == huella => {
                        let ahora = ctx.ahora;
                        ctx.pares
                            .dar_alta(&ok.nombre_dispositivo, &huella, &ok.clave_pub, ahora);
                        self.esperando_pin = false;
                        Salida::new()
                            .con(Suceso::ParEmparejado {
                                huella,
                                nombre: ok.nombre_dispositivo.clone(),
                            })
                            .con(Suceso::Aviso {
                                texto: format!("emparejado con {}", ok.nombre_dispositivo),
                            })
                    }
                    _ => {
                        // El dispositivo presentó una clave que no cuadra con su
                        // huella: no se guarda nada y no se firma el reto.
                        self.esperando_pin = false;
                        Salida::new()
                            .con(Suceso::Rechazo {
                                motivo: Motivo::HuellaNoCoincide,
                                detalle: huella,
                            })
                            .con(Suceso::Aviso {
                                texto: "el dispositivo presentó una clave que no corresponde a su huella".into(),
                            })
                            .cerrar()
                    }
                }
            }
            Mensaje::PairRechazado(r) => {
                self.esperando_pin = false;
                Salida::new().con(Suceso::Aviso {
                    texto: format!("emparejamiento rechazado: {}", r.mensaje),
                })
            }
            Mensaje::AuthChallenge(c) => self.on_reto(c, ctx),
            Mensaje::Estado(est) => Salida::new().con(Suceso::Aviso {
                texto: match &est.sesion_id {
                    Some(id) => format!("sesión {id}"),
                    None => "sin sesión".into(),
                },
            }),
            Mensaje::Error(err) => {
                let texto = match err.code {
                    CodigoError::busy => format!(
                        "el dispositivo está ocupado (sesión {})",
                        err.sesion_en_curso.unwrap_or_default()
                    ),
                    CodigoError::not_paired => "el dispositivo no reconoce a este diseñador".into(),
                    _ => format!("error del dispositivo: {}", err.mensaje),
                };
                let cerrar = matches!(
                    err.code,
                    CodigoError::version_no_soportada | CodigoError::protocolo | CodigoError::firma_invalida
                );
                let s = Salida::new().con(Suceso::Aviso { texto });
                if cerrar {
                    s.cerrar()
                } else {
                    s
                }
            }
            Mensaje::SessionEnd(f) => {
                let era = matches!(&self.fase, Fase::Sesion { sesion_id, .. } if *sesion_id == f.sesion_id);
                if era {
                    self.fase = Fase::Saludado;
                }
                Salida::new()
                    .con(Suceso::SesionCerrada { motivo: f.motivo })
                    .cerrar()
            }
            otro => Salida::new()
                .con(Suceso::Rechazo {
                    motivo: Motivo::Protocolo,
                    detalle: format!("mensaje inesperado ({otro:?})"),
                })
                .cerrar(),
        }
    }

    /// D14.3: antes de firmar, el diseñador verifica AL dispositivo. Firmar un
    /// reto de un dispositivo que no sabemos quién es es entregar la identidad.
    fn on_reto(&mut self, c: AuthChallenge, ctx: &mut CtxDisenador<'_>) -> Salida {
        let huella = c.huella_dispositivo.trim().to_ascii_lowercase();
        let clave = ctx
            .pares
            .conocer(&huella)
            .map(|p| p.clave_pub.as_str())
            .filter(|cp| !cp.is_empty())
            .and_then(clave32_desde_b64);
        let clave = match clave {
            Some(k) => k,
            None => {
                return Salida::new()
                    .con(Suceso::Rechazo {
                        motivo: Motivo::SpkiDesconocido,
                        detalle: huella,
                    })
                    .con(Suceso::Aviso {
                        texto: "el reto viene de un dispositivo no emparejado; no se firma".into(),
                    })
                    .cerrar()
            }
        };
        let canon = canon_autenticacion(&huella, &ctx.claves.huella(), &c.nonce);
        if !super::clave::verificar(&clave, &canon, &c.firma_dispositivo) {
            return Salida::new()
                .con(Suceso::Rechazo {
                    motivo: Motivo::FirmaInvalida,
                    detalle: huella,
                })
                .con(Suceso::Aviso {
                    texto: "la firma del dispositivo no verifica; posible intermediario".into(),
                })
                .cerrar();
        }
        let firma = ctx.claves.firmar(&canon);
        self.fase = Fase::Sesion {
            sesion_id: id_sesion(&c.nonce, &ctx.claves.huella(), ctx.ahora),
            huella: huella.clone(),
        };
        Salida::new()
            .msg(Mensaje::AuthResponde(AuthResponde {
                huella: ctx.claves.huella(),
                firma,
            }))
            .con(Suceso::SesionAbierta {
                sesion_id: match &self.fase {
                    Fase::Sesion { sesion_id, .. } => sesion_id.clone(),
                    _ => String::new(),
                },
                huella,
            })
    }
}

impl Salida {
    /// Salida vacía (el rol no manda nada).
    pub fn new() -> Self {
        Self::default()
    }
}

// ══════════════════════════════════════════════════════════════════════════
// Pruebas de la máquina completa (U2 y U3 del spec, ya de verdad)
// ══════════════════════════════════════════════════════════════════════════

#[cfg(test)]
mod pruebas {
    use super::*;
    use crate::enlace::canal::pares::AlmacenPares;

    const AH: i64 = 1_795_000_000;
    const PIN: &str = "004213";

    /// Los dos extremos de una conversación, con sus propias claves y almacenes.
    struct Esc {
        cd: ParClaves,
        cz: ParClaves,
        pd: AlmacenPares,
        pz: AlmacenPares,
        ventana: Option<(String, i64)>,
        sesion: Option<(String, String)>,
    }

    impl Esc {
        fn nuevo() -> Self {
            Esc {
                cd: ParClaves::generar(),
                cz: ParClaves::generar(),
                pd: AlmacenPares::default(),
                pz: AlmacenPares::default(),
                ventana: None,
                sesion: None,
            }
        }
        fn abrir_ventana(&mut self) {
            self.ventana = Some((PIN.into(), AH + 60));
        }
    }

    fn desafio(msjs: &[Mensaje]) -> AuthChallenge {
        msjs
            .iter()
            .find_map(|m| match m {
                Mensaje::AuthChallenge(c) => Some(c.clone()),
                _ => None,
            })
            .expect("se esperaba un auth_challenge")
    }

    fn respuesta(msjs: &[Mensaje]) -> AuthResponde {
        msjs.iter()
            .find_map(|m| match m {
                Mensaje::AuthResponde(r) => Some(r.clone()),
                _ => None,
            })
            .expect("se esperaba un auth_responde")
    }

    fn error_de(msjs: &[Mensaje]) -> CodigoError {
        msjs.iter()
            .find_map(|m| match m {
                Mensaje::Error(e) => Some(e.code),
                _ => None,
            })
            .expect("se esperaba un error")
    }

    /// Código del `pair_rechazado` (los rechazos de emparejamiento no viajan en
    /// `error`: son otra pareja de ida y vuelta).
    fn rechazo_de(msjs: &[Mensaje]) -> CodigoError {
        msjs.iter()
            .find_map(|m| match m {
                Mensaje::PairRechazado(r) => Some(r.codigo),
                _ => None,
            })
            .expect("se esperaba un pair_rechazado")
    }

    /// El diseñador se traga lo que mandó el teléfono, en orden: primero el
    /// `pair_ok` (que es donde guarda la clave del dispositivo) y después el
    /// reto. Devuelve todo lo que salió.
    fn paso_disenador(
        rz: &mut RolDisenador,
        zx: &mut CtxDisenador<'_>,
        mensajes: &[Mensaje],
    ) -> Vec<Mensaje> {
        let mut acum = Vec::new();
        for m in mensajes {
            let s = rz.tratar(m.clone(), zx);
            acum.extend(s.mensajes);
        }
        acum
    }

    /// AC1: emparejar con PIN y abrir sesión con autenticación mutua.
    #[test]
    fn emparejar_con_pin_y_autenticar_mutuo() {
        let mut e = Esc::nuevo();
        e.abrir_ventana();
        let mut rd = RolDispositivo::nuevo();
        let mut rz = RolDisenador::nuevo();
        let mut dx = CtxDispositivo {
            claves: &e.cd,
            pares: &mut e.pd,
            nombre: "epo2",
            version_navius: "1.0.17",
            ahora: AH,
            ventana_pin: &mut e.ventana,
            sesion: &mut e.sesion,
        };
        let mut zx = CtxDisenador {
            claves: &e.cz,
            pares: &mut e.pz,
            nombre: "despacho",
            version: "0.1",
            ahora: AH,
        };

        // Saludo: el teléfono aún no conoce al diseñador, no retas nada.
        let h = Mensaje::Hello(rz.hello(&zx));
        let s = rd.tratar(h, &mut dx);
        assert!(s.mensajes.is_empty() && !s.cerrar, "saludo sin emparejar no retas");

        // pair_begin con PIN: pair_ok (con la clave del teléfono) y reto.
        let pb = Mensaje::PairBegin(rz.pair_begin(&zx, PIN));
        let s = rd.tratar(pb, &mut dx);
        assert!(s
            .sucesos
            .iter()
            .any(|x| matches!(x, Suceso::ParEmparejado { .. })));
        let ok = match &s.mensajes[0] {
            Mensaje::PairOk(o) => o.clone(),
            otro => panic!("se esperaba pair_ok, llegó {otro:?}"),
        };
        assert_eq!(ok.huella_dispositivo, e.cd.huella());
        assert_eq!(ok.clave_pub, e.cd.clave_pub_b64());
        let ch = desafio(&s.mensajes);
        assert_eq!(ch.huella_dispositivo, e.cd.huella());

        // El diseñador procesa pair_ok (guarda la clave del teléfono) y verifica
        // al teléfono antes de firmar nada.
        let sal = paso_disenador(&mut rz, &mut zx, &s.mensajes);
        let r = respuesta(&sal);
        assert_eq!(r.huella, e.cz.huella());

        // Y el teléfono al diseñador: sesión abierta y par apuntado.
        let s = rd.tratar(Mensaje::AuthResponde(r), &mut dx);
        let id = match &s.sucesos[..] {
            [Suceso::SesionAbierta { sesion_id, huella }] => {
                assert_eq!(huella, &e.cz.huella());
                sesion_id.clone()
            }
            otros => panic!("sucesos inesperados: {otros:?}"),
        };
        assert_eq!(*dx.sesion, Some((id.clone(), e.cz.huella())));
        let est = rd.estado(&dx, rd.sesion().is_some());
        assert_eq!(est.sesion_id.as_deref(), Some(id.as_str()));
        assert_eq!(est.emparejados, 1);
        assert_eq!(dx.pares.conocer(&e.cz.huella()).unwrap().clave_pub, e.cz.clave_pub_b64());
        // El PIN se consumió con el intento (D9).
        assert!(dx.ventana_pin.is_none());
    }

    /// §2.4 / D14.4: un par ya emparejado reconecta sin PIN.
    #[test]
    fn reconexion_sin_pin_por_huella_conocida() {
        let mut e = Esc::nuevo();
        e.abrir_ventana();
        let mut rd = RolDispositivo::nuevo();
        let mut rz = RolDisenador::nuevo();
        let mut dx = CtxDispositivo {
            claves: &e.cd,
            pares: &mut e.pd,
            nombre: "epo2",
            version_navius: "1.0.17",
            ahora: AH,
            ventana_pin: &mut e.ventana,
            sesion: &mut e.sesion,
        };
        let mut zx = CtxDisenador {
            claves: &e.cz,
            pares: &mut e.pz,
            nombre: "despacho",
            version: "0.1",
            ahora: AH,
        };
        rd.tratar(Mensaje::Hello(rz.hello(&zx)), &mut dx);
        let s = rd.tratar(Mensaje::PairBegin(rz.pair_begin(&zx, PIN)), &mut dx);
        paso_disenador(&mut rz, &mut zx, &s.mensajes);

        // Conexión nueva (otra máquina, mismo teléfono y mismo almacén).
        let mut rd2 = RolDispositivo::nuevo();
        let h = Mensaje::Hello(rz.hello(&zx));
        let s = rd2.tratar(h, &mut dx);
        match &s.sucesos[..] {
            [Suceso::Reconectado { huella, nombre }] => {
                assert_eq!(huella, &e.cz.huella());
                assert_eq!(nombre, "despacho");
            }
            otros => panic!("se esperaba Reconectado, llegó {otros:?}"),
        }
        let ch = desafio(&s.mensajes);
        // La ventana de PIN sigue cerrada: no hizo falta.
        assert!(dx.ventana_pin.is_none());
        let s = rz.tratar(Mensaje::AuthChallenge(ch), &mut zx);
        let s = rd2.tratar(Mensaje::AuthResponde(respuesta(&s.mensajes)), &mut dx);
        assert!(s
            .sucesos
            .iter()
            .any(|x| matches!(x, Suceso::SesionAbierta { .. })));
    }

    /// AC3: con una sesión en curso, el segundo par recibe `busy`.
    #[test]
    fn segundo_par_recibe_busy() {
        let mut e = Esc::nuevo();
        // Primero existe un segundo par legítimo («invasor»), y la ventana de
        // PIN abierta: todo el estado del teléfono se prepara antes de pedir
        // los préstamos que usa `CtxDispositivo`.
        let cz2 = ParClaves::generar();
        let huella2 = cz2.huella();
        e.pd.dar_alta("invasor", &huella2, &cz2.clave_pub_b64(), AH);
        e.abrir_ventana();
        let mut rz = RolDisenador::nuevo();
        let mut zx = CtxDisenador {
            claves: &e.cz,
            pares: &mut e.pz,
            nombre: "despacho",
            version: "0.1",
            ahora: AH,
        };
        let mut rd = RolDispositivo::nuevo();
        let mut dx = CtxDispositivo {
            claves: &e.cd,
            pares: &mut e.pd,
            nombre: "epo2",
            version_navius: "1.0.17",
            ahora: AH,
            ventana_pin: &mut e.ventana,
            sesion: &mut e.sesion,
        };
        rd.tratar(Mensaje::Hello(rz.hello(&zx)), &mut dx);
        let s = rd.tratar(Mensaje::PairBegin(rz.pair_begin(&zx, PIN)), &mut dx);
        let r = respuesta(&paso_disenador(&mut rz, &mut zx, &s.mensajes));
        rd.tratar(Mensaje::AuthResponde(r), &mut dx);
        assert!(dx.sesion.is_some(), "el primero tiene la sesión");

        // El segundo par se presenta con su huella: se le reta y se autentica,
        // pero la sesión está ocupada.
        let mut rd2 = RolDispositivo::nuevo();
        let h2 = Mensaje::Hello(Hello {
            canal_version: VERSION_CANAL.into(),
            producto: "route-designer".into(),
            version: "0.1".into(),
            dispositivo_id: "invasor".into(),
            ts: AH * 1000,
            huella_disenador: huella2.clone(),
        });
        let s = rd2.tratar(h2, &mut dx);
        let ch = desafio(&s.mensajes);
        let canon = canon_autenticacion(&e.cd.huella(), &huella2, &ch.nonce);
        let r2 = AuthResponde {
            huella: huella2.clone(),
            firma: cz2.firmar(&canon),
        };
        let s = rd2.tratar(Mensaje::AuthResponde(r2), &mut dx);
        assert_eq!(error_de(&s.mensajes), CodigoError::busy);
        assert!(s
            .mensajes
            .iter()
            .any(|m| matches!(m, Mensaje::Error(e2) if e2.sesion_en_curso.is_some())));
        // La sesión del primero intacta.
        assert_eq!(dx.sesion.as_ref().unwrap().1, e.cz.huella());
    }

    /// AC4: revocar al diseñador en curso corta la sesión con `session_end`.
    #[test]
    fn revocar_corta_la_sesion() {
        let mut e = Esc::nuevo();
        e.abrir_ventana();
        let mut rd = RolDispositivo::nuevo();
        let mut rz = RolDisenador::nuevo();
        let mut dx = CtxDispositivo {
            claves: &e.cd,
            pares: &mut e.pd,
            nombre: "epo2",
            version_navius: "1.0.17",
            ahora: AH,
            ventana_pin: &mut e.ventana,
            sesion: &mut e.sesion,
        };
        let mut zx = CtxDisenador {
            claves: &e.cz,
            pares: &mut e.pz,
            nombre: "despacho",
            version: "0.1",
            ahora: AH,
        };
        rd.tratar(Mensaje::Hello(rz.hello(&zx)), &mut dx);
        let s = rd.tratar(Mensaje::PairBegin(rz.pair_begin(&zx, PIN)), &mut dx);
        let r = respuesta(&paso_disenador(&mut rz, &mut zx, &s.mensajes));
        rd.tratar(Mensaje::AuthResponde(r), &mut dx);

        let s = rd.cortar(&mut dx, "revocado");
        assert!(s.cerrar);
        assert!(matches!(
            &s.mensajes[..],
            [Mensaje::SessionEnd(f)] if f.motivo == "revocado"
        ));
        assert!(dx.sesion.is_none());
        assert_eq!(rd.sesion(), None);
    }

    /// D9: un PIN malo mata la ventana; el bueno ya no vale.
    #[test]
    fn un_intento_por_ventana() {
        let mut e = Esc::nuevo();
        e.abrir_ventana();
        let mut rz = RolDisenador::nuevo();
        let mut rd = RolDispositivo::nuevo();
        let mut dx = CtxDispositivo {
            claves: &e.cd,
            pares: &mut e.pd,
            nombre: "epo2",
            version_navius: "1.0.17",
            ahora: AH,
            ventana_pin: &mut e.ventana,
            sesion: &mut e.sesion,
        };
        let zx = CtxDisenador {
            claves: &e.cz,
            pares: &mut e.pz,
            nombre: "despacho",
            version: "0.1",
            ahora: AH,
        };
        rd.tratar(Mensaje::Hello(rz.hello(&zx)), &mut dx);
        let malo = Mensaje::PairBegin(rz.pair_begin(&zx, "999999"));
        let s = rd.tratar(malo, &mut dx);
        assert_eq!(rechazo_de(&s.mensajes), CodigoError::pin_malo);
        // Segundo intento con el PIN correcto: sin ventana.
        let bueno = Mensaje::PairBegin(rz.pair_begin(&zx, PIN));
        let s = rd.tratar(bueno, &mut dx);
        assert_eq!(rechazo_de(&s.mensajes), CodigoError::pin_no_vigente);
        assert!(dx.pares.pares.is_empty(), "nada emparejado con el PIN malo");
    }

    /// PIN caducado (los 60 s de D9).
    #[test]
    fn pin_caducado_no_empareja() {
        let mut e = Esc::nuevo();
        e.ventana = Some((PIN.into(), AH - 1));
        let mut rz = RolDisenador::nuevo();
        let mut rd = RolDispositivo::nuevo();
        let mut dx = CtxDispositivo {
            claves: &e.cd,
            pares: &mut e.pd,
            nombre: "epo2",
            version_navius: "1.0.17",
            ahora: AH,
            ventana_pin: &mut e.ventana,
            sesion: &mut e.sesion,
        };
        let zx = CtxDisenador {
            claves: &e.cz,
            pares: &mut e.pz,
            nombre: "despacho",
            version: "0.1",
            ahora: AH,
        };
        let s = rd.tratar(Mensaje::PairBegin(rz.pair_begin(&zx, PIN)), &mut dx);
        assert_eq!(rechazo_de(&s.mensajes), CodigoError::pin_no_vigente);
        assert!(s
            .sucesos
            .iter()
            .any(|x| matches!(x, Suceso::Rechazo { motivo: Motivo::PinCaducado, .. })));
    }

    /// D14.2: la huella tiene que salir de la clave que se entrega.
    #[test]
    fn huella_que_no_corresponde_a_la_clave_se_rechaza() {
        let mut e = Esc::nuevo();
        e.abrir_ventana();
        let otro = ParClaves::generar();
        let pb = PairBegin {
            nombre: "embustero".into(),
            huella_pub: e.cz.huella(),
            pin: PIN.into(),
            clave_pub: otro.clave_pub_b64(), // la de otro, no la declarada
        };
        let mut rd = RolDispositivo::nuevo();
        let mut dx = CtxDispositivo {
            claves: &e.cd,
            pares: &mut e.pd,
            nombre: "epo2",
            version_navius: "1.0.17",
            ahora: AH,
            ventana_pin: &mut e.ventana,
            sesion: &mut e.sesion,
        };
        let s = rd.tratar(Mensaje::PairBegin(pb), &mut dx);
        // D16: esto se comprueba antes de gastar la ventana. No es un rechazo de
        // emparejamiento (que presupone un intento serio): es un cuadro que no
        // puede ser de quien dice ser, y se corta como error de protocolo.
        assert!(s.cerrar, "clave que no cuadra con la huella: se cierra");
        assert!(
            matches!(&s.mensajes[0], Mensaje::Error(e) if e.code == CodigoError::protocolo),
            "se esperaba error{{protocolo}}, llegó {:?}",
            s.mensajes
        );
        assert!(dx.pares.pares.is_empty(), "y no queda par dado de alta");
        assert!(dx.ventana_pin.is_some(), "ni la ventana consumida");
    }

    /// U3: una firma que no verifica no abre sesión, y se anota.
    #[test]
    fn firma_manipulada_no_abre_sesion() {
        let mut e = Esc::nuevo();
        e.abrir_ventana();
        let mut rd = RolDispositivo::nuevo();
        let mut rz = RolDisenador::nuevo();
        let mut dx = CtxDispositivo {
            claves: &e.cd,
            pares: &mut e.pd,
            nombre: "epo2",
            version_navius: "1.0.17",
            ahora: AH,
            ventana_pin: &mut e.ventana,
            sesion: &mut e.sesion,
        };
        let zx = CtxDisenador {
            claves: &e.cz,
            pares: &mut e.pz,
            nombre: "despacho",
            version: "0.1",
            ahora: AH,
        };
        rd.tratar(Mensaje::Hello(rz.hello(&zx)), &mut dx);
        let s = rd.tratar(Mensaje::PairBegin(rz.pair_begin(&zx, PIN)), &mut dx);
        let ch = desafio(&s.mensajes);
        // La firma la calcula sobre otro nonce (el del reto no).
        let canon = canon_autenticacion(&e.cd.huella(), &e.cz.huella(), "OtroNonce");
        let r = AuthResponde {
            huella: e.cz.huella(),
            firma: e.cz.firmar(&canon),
        };
        let s = rd.tratar(Mensaje::AuthResponde(r), &mut dx);
        assert_eq!(error_de(&s.mensajes), CodigoError::firma_invalida);
        assert!(s.cerrar);
        assert!(dx.sesion.is_none());
        assert!(ch.nonce.len() > 20, "el reto lleva nonce de 32 bytes en base64");
    }

    /// Y al revés (D14.3): si el que reta no demuestra ser el dispositivo
    /// emparejado, el diseñador NO firma. Firmar sería entregar la identidad.
    #[test]
    fn disenador_no_firma_a_quien_no_demuestra_quien_es() {
        let mut e = Esc::nuevo();
        // El diseñador tiene emparejado al teléfono.
        e.pz.dar_alta("epo2", &e.cd.huella(), &e.cd.clave_pub_b64(), AH);
        let mut rz = RolDisenador::nuevo();
        let mut zx = CtxDisenador {
            claves: &e.cz,
            pares: &mut e.pz,
            nombre: "despacho",
            version: "0.1",
            ahora: AH,
        };
        // intermediario: retar con la huella correcta y una firma de otra clave
        let intruso = ParClaves::generar();
        let canon = canon_autenticacion(&e.cd.huella(), &e.cz.huella(), "AAEC");
        let ajeno = AuthChallenge {
            nonce: "AAEC".into(),
            huella_dispositivo: e.cd.huella(),
            firma_dispositivo: intruso.firmar(&canon),
        };
        let s = rz.tratar(Mensaje::AuthChallenge(ajeno), &mut zx);
        assert!(s.mensajes.is_empty(), "no se firma nada verificado a medias");
        assert!(s.cerrar);

        // Caso distinto: reto de un dispositivo con el que no hay par.
        let desconocido = AuthChallenge {
            nonce: "AAEC".into(),
            huella_dispositivo: ParClaves::generar().huella(),
            firma_dispositivo: b64(&[0u8; 64]),
        };
        let s = rz.tratar(Mensaje::AuthChallenge(desconocido), &mut zx);
        assert!(s.mensajes.is_empty() && s.cerrar);
    }

    /// AC5: versión de canal distinta se avisa y se corta, sin negociar.
    #[test]
    fn version_incompatible_corta() {
        let mut e = Esc::nuevo();
        let mut rd = RolDispositivo::nuevo();
        let mut dx = CtxDispositivo {
            claves: &e.cd,
            pares: &mut e.pd,
            nombre: "epo2",
            version_navius: "1.0.17",
            ahora: AH,
            ventana_pin: &mut e.ventana,
            sesion: &mut e.sesion,
        };
        let h = Hello {
            canal_version: "2.0".into(),
            producto: "route-designer".into(),
            version: "9".into(),
            dispositivo_id: "despacho".into(),
            ts: AH * 1000,
            huella_disenador: String::new(),
        };
        let s = rd.tratar(Mensaje::Hello(h), &mut dx);
        assert_eq!(error_de(&s.mensajes), CodigoError::version_no_soportada);
        assert!(s.cerrar);
    }

    /// Un par guardado por una versión anterior (sin `clave_pub`) no autentica:
    /// mejor pedir emparejamiento otra vez que fingir una verificación.
    #[test]
    fn par_anticuado_sin_clave_publica_no_autentica() {
        let mut e = Esc::nuevo();
        let vieja = ParClaves::generar();
        e.pd.dar_alta("de antes", &vieja.huella(), "", AH);
        let mut rd = RolDispositivo::nuevo();
        let mut dx = CtxDispositivo {
            claves: &e.cd,
            pares: &mut e.pd,
            nombre: "epo2",
            version_navius: "1.0.17",
            ahora: AH,
            ventana_pin: &mut e.ventana,
            sesion: &mut e.sesion,
        };
        let h = Hello {
            canal_version: VERSION_CANAL.into(),
            producto: "route-designer".into(),
            version: "0.1".into(),
            dispositivo_id: "de antes".into(),
            ts: AH * 1000,
            huella_disenador: vieja.huella(),
        };
        let s = rd.tratar(Mensaje::Hello(h), &mut dx);
        assert_eq!(error_de(&s.mensajes), CodigoError::not_paired);
        assert!(!s.cerrar, "se avisa, la conexión sigue viva para emparejar");
        assert!(s
            .sucesos
            .iter()
            .any(|x| matches!(x, Suceso::Rechazo { motivo: Motivo::ParAnticuado, .. })));
    }

    /// El que pretende una huella que no existe se queda en `not_paired`.
    #[test]
    fn responder_por_una_huella_no_emparejada_no_abre_sesion() {
        let mut e = Esc::nuevo();
        e.abrir_ventana();
        let mut rd = RolDispositivo::nuevo();
        let mut rz = RolDisenador::nuevo();
        let mut dx = CtxDispositivo {
            claves: &e.cd,
            pares: &mut e.pd,
            nombre: "epo2",
            version_navius: "1.0.17",
            ahora: AH,
            ventana_pin: &mut e.ventana,
            sesion: &mut e.sesion,
        };
        let zx = CtxDisenador {
            claves: &e.cz,
            pares: &mut e.pz,
            nombre: "despacho",
            version: "0.1",
            ahora: AH,
        };
        rd.tratar(Mensaje::Hello(rz.hello(&zx)), &mut dx);
        let s = rd.tratar(Mensaje::PairBegin(rz.pair_begin(&zx, PIN)), &mut dx);
        let ch = desafio(&s.mensajes);
        let impostor = ParClaves::generar();
        let canon = canon_autenticacion(&e.cd.huella(), &impostor.huella(), &ch.nonce);
        let r = AuthResponde {
            huella: impostor.huella(),
            firma: impostor.firmar(&canon),
        };
        let s = rd.tratar(Mensaje::AuthResponde(r), &mut dx);
        assert_eq!(error_de(&s.mensajes), CodigoError::not_paired);
        assert!(s.cerrar);
        assert!(dx.sesion.is_none());
    }

    /// Fuera de secuencia (p. ej. `auth_responde` sin haber retado) es error de
    /// protocolo y corta.
    #[test]
    fn fuera_de_secuencia_corta() {
        let mut e = Esc::nuevo();
        let mut rd = RolDispositivo::nuevo();
        let mut dx = CtxDispositivo {
            claves: &e.cd,
            pares: &mut e.pd,
            nombre: "epo2",
            version_navius: "1.0.17",
            ahora: AH,
            ventana_pin: &mut e.ventana,
            sesion: &mut e.sesion,
        };
        let r = AuthResponde {
            huella: "a".repeat(64),
            firma: b64(&[0u8; 64]),
        };
        let s = rd.tratar(Mensaje::AuthResponde(r), &mut dx);
        assert_eq!(error_de(&s.mensajes), CodigoError::protocolo);
        assert!(s.cerrar);
    }

    /// La caída del socket libera la sesión global (si no, el teléfono quedaría
    /// «ocupado» para siempre tras un portazo).
    #[test]
    fn caida_del_socket_libera_la_sesion() {
        let mut e = Esc::nuevo();
        e.abrir_ventana();
        let mut rd = RolDispositivo::nuevo();
        let mut rz = RolDisenador::nuevo();
        let mut dx = CtxDispositivo {
            claves: &e.cd,
            pares: &mut e.pd,
            nombre: "epo2",
            version_navius: "1.0.17",
            ahora: AH,
            ventana_pin: &mut e.ventana,
            sesion: &mut e.sesion,
        };
        let mut zx = CtxDisenador {
            claves: &e.cz,
            pares: &mut e.pz,
            nombre: "despacho",
            version: "0.1",
            ahora: AH,
        };
        rd.tratar(Mensaje::Hello(rz.hello(&zx)), &mut dx);
        let s = rd.tratar(Mensaje::PairBegin(rz.pair_begin(&zx, PIN)), &mut dx);
        let r = respuesta(&paso_disenador(&mut rz, &mut zx, &s.mensajes));
        rd.tratar(Mensaje::AuthResponde(r), &mut dx);
        assert!(dx.sesion.is_some());
        let cayo = rd.conexion_cerrada(&mut dx);
        assert_eq!(cayo.as_deref(), Some(e.cz.huella().as_str()));
        assert!(dx.sesion.is_none());
    }

    // ─── D16: lo que se dice antes de saber con quién se habla ───────────────

    /// AC/D16: el `estado` que pide quien no está autentificado no puede decir
    /// si hay una ventana de emparejamiento abierta ni cuántos segundos le
    /// quedan. Es la señal que le dice a alguien de la LAN «el humano está
    /// emparejando ahora: aprisa». La forma del mensaje no cambia; se queda en
    /// reposo el valor.
    #[test]
    fn estado_sin_sesion_no_delata_la_ventana() {
        let (mut e, mut rd, mut rz) = (Esc::nuevo(), RolDispositivo::nuevo(), RolDisenador::nuevo());
        e.abrir_ventana();
        let (cd, pd, ven, ses) = (&e.cd, &mut e.pd, &mut e.ventana, &mut e.sesion);
        let mut dx = CtxDispositivo {
            claves: cd,
            pares: pd,
            nombre: "epo2",
            version_navius: "1.0.17",
            ahora: AH,
            ventana_pin: ven,
            sesion: ses,
        };
        let (cz, pz) = (&e.cz, &mut e.pz);
        let mut zx = CtxDisenador { claves: cz, pares: pz, nombre: "despacho", version: "0.1", ahora: AH };

        rd.tratar(Mensaje::Hello(rz.hello(&zx)), &mut dx);
        let s = rd.tratar(Mensaje::EstadoReq, &mut dx);
        match &s.mensajes[0] {
            Mensaje::Estado(est) => {
                assert_eq!(est.pin_vigente_s, 0, "sin sesión no se enseña la ventana");
                assert!(est.escuchando, "eso sí es inocuo y la UI lo necesita");
            }
            otro => panic!("se esperaba estado, llegó {otro:?}"),
        }

        // Con sesión abierta y ventana vuelta a abrir, el diseñador autentificado
        // sí ve la cuenta atrás.
        let s = rd.tratar(Mensaje::PairBegin(rz.pair_begin(&zx, PIN)), &mut dx);
        let r = respuesta(&paso_disenador(&mut rz, &mut zx, &s.mensajes));
        rd.tratar(Mensaje::AuthResponde(r), &mut dx);
        assert!(dx.sesion.is_some(), "con la sesión hecha");
        *dx.ventana_pin = Some((PIN.into(), AH + 60));
        let s = rd.tratar(Mensaje::EstadoReq, &mut dx);
        match &s.mensajes[0] {
            Mensaje::Estado(est) => assert_eq!(est.pin_vigente_s, 60, "autenticado sí ve los segundos"),
            otro => panic!("se esperaba estado, llegó {otro:?}"),
        }
    }

    /// D9/D16: quemar la ventana de emparejamiento es barato para quien esté en
    /// la red si el cuadro se valida después de consumirla. Un `pair_begin` sin
    /// clave pública coherente no puede emparejar a nadie, así que no gasta el
    /// único intento del humano.
    #[test]
    fn pair_begin_sin_clave_coherente_no_quema_la_ventana() {
        let (mut e, mut rd, mut rz) = (Esc::nuevo(), RolDispositivo::nuevo(), RolDisenador::nuevo());
        e.abrir_ventana();
        let (cd, pd, ven, ses) = (&e.cd, &mut e.pd, &mut e.ventana, &mut e.sesion);
        let mut dx = CtxDispositivo {
            claves: cd,
            pares: pd,
            nombre: "epo2",
            version_navius: "1.0.17",
            ahora: AH,
            ventana_pin: ven,
            sesion: ses,
        };
        let (cz, pz) = (&e.cz, &mut e.pz);
        let zx = CtxDisenador { claves: cz, pares: pz, nombre: "despacho", version: "0.1", ahora: AH };

        rd.tratar(Mensaje::Hello(rz.hello(&zx)), &mut dx);
        let basura = Mensaje::PairBegin(PairBegin {
            nombre: "alimaña".into(),
            huella_pub: e.cz.huella(),
            pin: "000000".into(),
            clave_pub: "no-es-base64-de-32-bytes".into(),
        });
        let s = rd.tratar(basura, &mut dx);
        assert!(s.cerrar, "un pair_begin inválido es error de protocolo: se cierra");
        assert!(
            matches!(&s.mensajes[0], Mensaje::Error(e) if e.code == CodigoError::protocolo),
            "se esperaba error{{protocolo}}, llegó {:?}",
            s.mensajes
        );
        assert!(dx.ventana_pin.is_some(), "la ventana sigue intacta");

        // Y el intento de verdad, con la ventana intacta, sigue funcionando.
        let s = rd.tratar(Mensaje::PairBegin(rz.pair_begin(&zx, PIN)), &mut dx);
        assert!(
            matches!(&s.mensajes[0], Mensaje::PairOk(_)),
            "el emparejamiento legítimo no se vio afectado: {:?}",
            s.mensajes
        );
    }

    /// D16: cada reto cuesta un `urandom` y una firma ed25519. Un `hello` por
    /// conexión; repetirle a este teléfono que se presente no le hace firmar
    /// otra cosa.
    #[test]
    fn hello_repetido_no_vuelve_a_firmar() {
        let (mut e, mut rd, mut rz) = (Esc::nuevo(), RolDispositivo::nuevo(), RolDisenador::nuevo());
        e.abrir_ventana();
        let (cd, pd, ven, ses) = (&e.cd, &mut e.pd, &mut e.ventana, &mut e.sesion);
        let mut dx = CtxDispositivo {
            claves: cd,
            pares: pd,
            nombre: "epo2",
            version_navius: "1.0.17",
            ahora: AH,
            ventana_pin: ven,
            sesion: ses,
        };
        let (cz, pz) = (&e.cz, &mut e.pz);
        let mut zx = CtxDisenador { claves: cz, pares: pz, nombre: "despacho", version: "0.1", ahora: AH };

        rd.tratar(Mensaje::Hello(rz.hello(&zx)), &mut dx);
        let s = rd.tratar(Mensaje::PairBegin(rz.pair_begin(&zx, PIN)), &mut dx);
        let r = respuesta(&paso_disenador(&mut rz, &mut zx, &s.mensajes));
        rd.tratar(Mensaje::AuthResponde(r), &mut dx);
        // Sesión abierta. Otro `hello`, el mismo de antes: ni reto ni nada.
        let s = rd.tratar(Mensaje::Hello(rz.hello(&zx)), &mut dx);
        assert!(
            s.mensajes.is_empty() && !s.cerrar,
            "un hello repetido no saca una firma nueva: {:?}",
            s.mensajes
        );
    }

    /// AC3: la exclusividad es por conexión, no por identidad. Dos conexiones
    /// del mismo diseñador autenticado no son «la misma sesión»: si se admiten,
    /// el shim se queda con una sola `sesion_conexion` y la revocación corta
    /// media sesión.
    #[test]
    fn segunda_conexion_del_mismo_par_tambien_recibe_busy() {
        let (mut e, mut rd, mut rz) = (Esc::nuevo(), RolDispositivo::nuevo(), RolDisenador::nuevo());
        e.abrir_ventana();
        let (cd, pd, ven, ses) = (&e.cd, &mut e.pd, &mut e.ventana, &mut e.sesion);
        let mut dx = CtxDispositivo {
            claves: cd,
            pares: pd,
            nombre: "epo2",
            version_navius: "1.0.17",
            ahora: AH,
            ventana_pin: ven,
            sesion: ses,
        };
        let (cz, pz) = (&e.cz, &mut e.pz);
        let mut zx = CtxDisenador { claves: cz, pares: pz, nombre: "despacho", version: "0.1", ahora: AH };

        rd.tratar(Mensaje::Hello(rz.hello(&zx)), &mut dx);
        let s = rd.tratar(Mensaje::PairBegin(rz.pair_begin(&zx, PIN)), &mut dx);
        let r = respuesta(&paso_disenador(&mut rz, &mut zx, &s.mensajes));
        rd.tratar(Mensaje::AuthResponde(r), &mut dx);
        assert!(dx.sesion.is_some(), "primera conexión en sesión");

        // Segunda conexión (otro rol), el mismo diseñador emparejado: la firma
        // es válida y aun así no entra.
        let mut rd2 = RolDispositivo::nuevo();
        let s = rd2.tratar(Mensaje::Hello(rz.hello(&zx)), &mut dx);
        let ch = desafio(&s.mensajes);
        let firma = e.cz.firmar(&canon_autenticacion(&e.cd.huella(), &e.cz.huella(), &ch.nonce));
        let s = rd2.tratar(
            Mensaje::AuthResponde(AuthResponde { huella: e.cz.huella(), firma }),
            &mut dx,
        );
        assert_eq!(
            error_de(&s.mensajes),
            CodigoError::busy,
            "la misma clave por dos conexiones no abre una segunda sesión"
        );
        assert!(s.sucesos.is_empty(), "y no anuncia sesión ninguna");
    }



}
