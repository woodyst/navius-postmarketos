//! Las dos máquinas del protocolo (D14.5): `RolDispositivo` (Navius) y
//! `RolDisenador` (Route Designer).
//!
//! Por qué existen: cada extremo tenía su propia máquina, y la duplicación
//! permitió que cada lado creyera cosas distintas del mismo protocolo (D14).
//! Aquí no hay Qt, ni sockets, ni relojes, ni ficheros: entra un mensaje (con el
//! canal y la secuencia de su cuadro) y salen los mensajes que hay que emitir y
//! los sucesos que la interfaz pinta. El `ahora` —segundos para lo que se mide
//! en segundos, `ahora_ms` para el reloj de sesión (AD-6)— y el almacén los
//! presta quien llama, así que las pruebas pueden congelar el tiempo y poner un
//! almacén en memoria.

use super::clave::{
    azar, b64, canon_autenticacion, clave32_desde_b64, huella_de_clave, ParClaves,
};
use super::emision::{RelojSesion, Veredicto};
use super::mensajes::{
    AuthChallenge, AuthResponde, ErrorCtl, EstadoDispositivo, Hello, PairBegin, PairOk,
    PairRechazado, RespuestaReloj, SessionEnd, SondaReloj,
};
use super::pares::AlmacenPares;
use super::{sha256_hex, CodigoError, Entrada, Mensaje, Motivo};

/// Versión del canal que hablan los dos extremos (cabecera `"1.0"`, D11).
pub const VERSION_CANAL: &str = "1.0";

/// Segundos que duran las dos esperas del contrato §5: el teléfono reserva la
/// sesión de un par que se cayó, y el diseñador reintenta solo, durante este
/// mismo plazo. Ni un lado espera indefinido ni el otro ocupa la sesión para
/// siempre.
pub const ESPERA_RECONEXION_S: i64 = 30;

/// Cada cuánto lo intenta el diseñador mientras la ventana de §5 está abierta.
pub const CADENCIA_REINTENTO_S: i64 = 2;

/// Lo que toca hacer con el socket en el latido del temporizador.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OrdenSocket {
    /// No hay nada que hacer (sin espera abierta).
    Nada,
    /// No hay socket: abrir uno.
    Abrir,
    /// Lo hay, pero lleva demasiado tiempo sin dar sesión: cortarlo (el latido
    /// siguiente abrirá otro).
    Cortar,
    /// El intento en vuelo todavía tiene su turno: no tocarlo.
    Esperar,
}

/// Decide qué hacer con el socket durante la ventana de §5. Vive en rd-core
/// porque las dos reglas que se juegan aquí son las que hacen que «reintenta
/// solo 30 s» funcione de verdad, y las dos se pueden romper sin que nadie se
/// dé cuenta:
///
/// * **No pisar un intento en marcha.** Si cada latido abre socket y el anterior
///   se aborta, el `hello` del reintento muere con él y la ventana entera se
///   consume sin un solo saludo: el enlace no se recupera nunca aunque el
///   teléfono esté al otro lado.
/// * **No dejar un intento colgado para siempre.** Un TCP que no llega a cifrar
///   tampoco puede ser la espera indefinida que §5 prohíbe: a la cadencia x2 se
///   corta y se vuelve a empezar.
///
/// `abierto_en` es el segundo en que se abrió el socket actual (0 si no lo hay).
pub fn orden_del_socket(
    esperando: bool,
    ahora: i64,
    proximo_intento: i64,
    socket_vivo: bool,
    abierto_en: i64,
) -> OrdenSocket {
    if !esperando {
        return OrdenSocket::Nada;
    }
    if ahora < proximo_intento {
        // No toca todavía. Si además hay un socket abierto, suya es la palabra.
        return if socket_vivo { OrdenSocket::Esperar } else { OrdenSocket::Nada };
    }
    if !socket_vivo {
        return OrdenSocket::Abrir;
    }
    if ahora - abierto_en >= 2 * CADENCIA_REINTENTO_S {
        return OrdenSocket::Cortar;
    }
    OrdenSocket::Esperar
}

/// La única sesión del teléfono (AC3), con la espera de reconexión de §5.
///
/// Mientras `espera_hasta` tiene valor la sesión está **reservada**: no la
/// puede tomar otro par (`busy`), pero el mismo par puede volver sin PIN y
/// seguir con el mismo id. La sueltan el plazo, `desactivar()` o una
/// revocación; nada más.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SesionGlobal {
    pub sesion_id: String,
    /// Huella del diseñador que la tiene.
    pub huella: String,
    /// Segundo en que vence la reserva (`None` con el par vivo).
    pub espera_hasta: Option<i64>,
}

impl SesionGlobal {
    pub fn nueva(sesion_id: impl Into<String>, huella: impl Into<String>) -> Self {
        SesionGlobal {
            sesion_id: sesion_id.into(),
            huella: huella.into(),
            espera_hasta: None,
        }
    }

    /// El par está caído y la sesión le espera.
    pub fn reservada(&self) -> bool {
        self.espera_hasta.is_some()
    }
}

/// Suelta la sesión de un par caído cuyo plazo venció y dice de quién era.
///
/// Es una función y no un método porque el estado vive en el contexto
/// compartido (lo ven todas las conexiones del teléfono), no en una máquina
/// concreta: el plazo que abrió una conexión lo puede cerrar cualquier otra.
pub fn caducar_espera(sesion: &mut Option<SesionGlobal>, ahora: i64) -> Option<String> {
    let vencida = match sesion.as_ref() {
        Some(s) => matches!(s.espera_hasta, Some(v) if ahora >= v),
        None => false,
    };
    if !vencida {
        return None;
    }
    sesion.take().map(|s| s.huella)
}

/// Estado del enlace del diseñador una vez hubo sesión (contrato §5).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum Enlace {
    /// Sin sesión todavía (o después de abortar).
    #[default]
    Inactivo,
    Vivo {
        sesion_id: String,
    },
    /// Se cayó: se reintenta solo hasta `vence_en` (segundos).
    Reintentando {
        sesion_id: String,
        vence_en: i64,
        intentos: u32,
    },
    /// Venció el plazo: dos acciones explícitas y ninguna espera indefinida.
    Perdido {
        sesion_id: String,
    },
}

impl Enlace {
    pub fn nombre(&self) -> &'static str {
        match self {
            Enlace::Inactivo => "inactivo",
            Enlace::Vivo { .. } => "vivo",
            Enlace::Reintentando { .. } => "reintentando",
            Enlace::Perdido { .. } => "perdido",
        }
    }

    pub fn sesion_id(&self) -> Option<&str> {
        match self {
            Enlace::Inactivo => None,
            Enlace::Vivo { sesion_id }
            | Enlace::Reintentando { sesion_id, .. }
            | Enlace::Perdido { sesion_id } => Some(sesion_id),
        }
    }

    pub fn perdido(&self) -> bool {
        matches!(self, Enlace::Perdido { .. })
    }

    /// Segundos que le quedan a la espera (0 si no hay).
    pub fn segundos_restantes(&self, ahora: i64) -> i64 {
        match self {
            Enlace::Reintentando { vence_en, .. } => (vence_en - ahora).max(0),
            _ => 0,
        }
    }
}

/// Lo que le toca hacer al transporte después de procesar un mensaje.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Suceso {
    /// Sesión abierta con un diseñador concreto (el teléfono la pinta en
    /// pantalla y el diseñador la marca como conectada).
    SesionAbierta { sesion_id: String, huella: String },
    /// §5: el mismo par volvió antes de los 30 s y **reanuda la MISMA sesión**
    /// (sin PIN, sin id nuevo: los dos extremos siguen hablando de lo mismo).
    SesionReanudada { sesion_id: String, huella: String },
    /// La reserva de 30 s venció sin que el par volviera: la sesión queda
    /// libre para otro.
    EsperaVencida { huella: String },
    /// AD-6: muestra nueva del reloj de sesión (offset y RTT publicados).
    RelojMedido {
        desfase_ms: i64,
        rtt_ms: i64,
        muestras: usize,
    },
    /// §5: el enlace se cayó y se reintenta solo, quedan estos segundos.
    EnlaceReintentando { sesion_id: String, segundos: i64 },
    /// §5: se acabó el plazo. Hacen falta las dos acciones explícitas.
    EnlacePerdido { sesion_id: String },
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
    /// `reanudar` es el id de sesión que el reto prometió (§5): si la reserva
    /// vence mientras el reto viaja, se respeta lo prometido — los dos extremos
    /// tienen que hablar del mismo `sesion_id`.
    Reto {
        nonce: String,
        huella: String,
        reanudar: Option<String>,
    },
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
    /// Epoch ms del mismo reloj: es el que sella las sondas del reloj de sesión
    /// (AD-6). Va aparte porque `ahora` mide PIN y esperas en segundos y
    /// cambiarlo de unidad habría roto media máquina.
    pub ahora_ms: i64,
    /// `(PIN, caduca_en_s)`. Dueña: la interfaz del teléfono. Un intento la
    /// consume, acierto o error (D9).
    pub ventana_pin: &'a mut Option<(String, i64)>,
    /// Sesión en curso `(id, huella del diseñador)`: solo una (AC3), y con la
    /// espera de reconexión de §5.
    pub sesion: &'a mut Option<SesionGlobal>,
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
    /// Ronda de sondas de reloj de esta conexión (AD-6).
    reloj: RelojSesion,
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

    /// Offset y RTT medidos con las sondas de esta conexión (AD-6).
    pub fn reloj(&self) -> &RelojSesion {
        &self.reloj
    }

    /// Arranca una ronda de sondas: la primera sale ya. Se hace al abrir sesión
    /// y (2.5) al empezar streaming (contrato §4).
    fn arrancar_reloj(&mut self, ahora_ms: i64) -> Salida {
        self.reloj.reiniciar();
        match self.reloj.siguiente_sonda(ahora_ms) {
            Some(s) => Salida::new().msg(Mensaje::SondaReloj(SondaReloj { t1: s.t1 })),
            None => Salida::new(),
        }
    }

    /// Respuesta de reloj recibida: si encaja con la sonda en vuelo deja
    /// muestra y, si la ronda sigue abierta, pide la siguiente.
    fn on_respuesta_reloj(&mut self, r: RespuestaReloj, ahora_ms: i64) -> Salida {
        let (v, siguiente) = self.reloj.recibir(r.t1, r.t2, r.t3, ahora_ms);
        let mut s = Salida::new();
        if v == Veredicto::Tomada {
            s = s.con(Suceso::RelojMedido {
                desfase_ms: self.reloj.desfase_ms(),
                rtt_ms: self.reloj.rtt_ms(),
                muestras: self.reloj.muestras(),
            });
        }
        // Tardia / RondaCompleta: no se toca nada y no se contesta nada.
        if let Some(sonda) = siguiente {
            s = s.msg(Mensaje::SondaReloj(SondaReloj { t1: sonda.t1 }));
        }
        s
    }

    /// Suelta la sesión si su reserva venció (lo llama el shim en su
    /// temporizador y en cada mensaje entrante: el plazo no puede alargarse
    /// porque nadie se conecte).
    pub fn caducar_espera(&mut self, ctx: &mut CtxDispositivo<'_>) -> Option<String> {
        caducar_espera(ctx.sesion, ctx.ahora)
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
        // §5: si a este par le estamos guardando la sesión, se lo decimos en el
        // reto para que reanude la MISMA (el id lo tiene el teléfono, y el
        // diseñador no puede adivinarlo: sale del nonce).
        let reanudar_sesion = ctx.sesion.as_ref().and_then(|s| {
            if s.reservada() && s.huella == huella {
                Some(s.sesion_id.clone())
            } else {
                None
            }
        });
        self.fase = Fase::Reto {
            nonce,
            huella: huella.to_string(),
            reanudar: reanudar_sesion.clone(),
        };
        Salida::new().msg(Mensaje::AuthChallenge(AuthChallenge {
            nonce: self.nonce_actual().to_string(),
            huella_dispositivo: ctx.claves.huella(),
            firma_dispositivo: firma,
            reanudar_sesion,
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
            sesion_id: ctx.sesion.as_ref().map(|s| s.sesion_id.clone()),
            version_navius: ctx.version_navius.to_string(),
            huella_dispositivo: ctx.claves.huella(),
        }
    }

    /// Punto de entrada: un mensaje recibido en esta conexión, con el canal y
    /// la secuencia de su cuadro.
    pub fn tratar(&mut self, entrada: Entrada, ctx: &mut CtxDispositivo<'_>) -> Salida {
        // Lo primero de todo: una reserva vencida libera la sesión antes de
        // decidir sobre este mensaje (si no, el par que llegue detrás vería
        // `busy` por una espera que ya no existe).
        let vencida = self.caducar_espera(ctx);
        let mut sal = self.tratar_mensaje(entrada, ctx);
        if let Some(huella) = vencida {
            sal.sucesos.insert(0, Suceso::EsperaVencida { huella });
        }
        sal
    }

    fn tratar_mensaje(&mut self, entrada: Entrada, ctx: &mut CtxDispositivo<'_>) -> Salida {
        let canal = entrada.canal;
        match entrada.mensaje {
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
            // AD-6: una sonda sólo se contesta dentro de la sesión. Fuera de
            // ella se ignora en silencio: llega tarde, y cortar por un retraso
            // de la red sería convertir la latencia en una caída.
            Mensaje::SondaReloj(s) => {
                if !matches!(self.fase, Fase::Sesion { .. }) {
                    return Salida::new();
                }
                let ahora = ctx.ahora_ms;
                Salida::new().msg(Mensaje::RespuestaReloj(RespuestaReloj {
                    t1: s.t1,
                    t2: ahora,
                    t3: ahora,
                }))
            }
            Mensaje::RespuestaReloj(r) => self.on_respuesta_reloj(r, ctx.ahora_ms),
            // Relleno del banco de carga: no es un mensaje de la sesión. Se
            // deja pasar sin decisión ni aviso (cientos por segundo).
            Mensaje::Relleno(_) => Salida::new(),
            // 3.2: los tipos del Fichero los resuelve el armazón ANTES de esta
            // máquina (igual que 14/16/17): el codec ya comprobó el canal y
            // aquí no hay nada que decidir de fases. Si llegaran aquí —una
            // entrada construida a mano, un armazón futuro— se dejan pasar en
            // silencio: cortar por un `file_trozo` tiraría el emparejamiento
            // vivo por un mensaje que no toca la sesión.
            Mensaje::FilePush(_)
            | Mensaje::FileTrozo(_)
            | Mensaje::FileReady(_)
            | Mensaje::PanelDecision(_)
            | Mensaje::SessionStart(_) => Salida::new(),
            Mensaje::SessionEnd(f) => {
                let id_local = match &self.fase {
                    Fase::Sesion { sesion_id, .. } => Some(sesion_id.clone()),
                    _ => None,
                };
                let era_dueno = id_local.as_deref() == Some(f.sesion_id.as_str());
                if era_dueno {
                    // Sólo se libera la sesión global si es ESTA la que se va:
                    // si no, estaríamos echando a otro que entró después.
                    let misma = ctx
                        .sesion
                        .as_ref()
                        .map(|s| s.sesion_id == f.sesion_id)
                        .unwrap_or(false);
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
                let q = format!("mensaje fuera de secuencia ({otro:?}) por el canal {}", canal.nombre());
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
                if let Some(s) = ctx.sesion.as_ref() {
                    let id = s.sesion_id.clone();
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
        let (nonce, huella_esperada, id_prometido) = match &self.fase {
            Fase::Reto {
                nonce,
                huella,
                reanudar,
            } => (nonce.clone(), huella.clone(), reanudar.clone()),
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
        // Autenticado. Dos casos, y la diferencia importa:
        //
        //  - §5: la sesión está RESERVADA a este mismo par, que se cayó hace
        //    menos de 30 s. Vuelve sin PIN y sigue con la MISMA sesión (mismo
        //    id: los dos extremos siguen hablando de lo mismo).
        //  - AC3: cualquier otra cosa —sesión viva, o reservada a otro— es
        //    `busy`. Admitir una segunda conexión dejaría dos `Fase::Sesion`
        //    vivas y una sola `sesion_conexion` en el shim: la revocación
        //    cortaría una y la otra se quedaría abierta creyéndose la dueña.
        let mut reanudar: Option<String> = None;
        let mut ocupada: Option<String> = None;
        match ctx.sesion.as_ref() {
            Some(s) if s.reservada() && s.huella == reclamada => {
                reanudar = Some(s.sesion_id.clone())
            }
            Some(s) => ocupada = Some(s.sesion_id.clone()),
            // La reserva venció mientras el reto viajaba: se cumple lo que se
            // prometió en el reto, que es lo que el diseñador ya se ha apuntado.
            None => reanudar = id_prometido,
        }
        if let Some(id_en_curso) = ocupada {
            return Salida::new().msg(Mensaje::Error(ErrorCtl {
                code: CodigoError::busy,
                mensaje: "ya hay otra sesión abierta".into(),
                que_hacer: "esperar a que termine".into(),
                sesion_en_curso: Some(id_en_curso),
            }));
        }
        let (id, suceso) = match reanudar {
            Some(id) => {
                // La reserva se consume: el par está vivo otra vez. Si la
                // reserva ya no estaba (venció durante el reto), se vuelve a
                // tomar con el MISMO id que se prometió.
                match ctx.sesion.as_mut() {
                    Some(s) if s.sesion_id == id => {
                        s.espera_hasta = None;
                        s.huella = reclamada.clone();
                    }
                    _ => {
                        *ctx.sesion = Some(SesionGlobal::nueva(id.clone(), reclamada.clone()))
                    }
                }
                (
                    id.clone(),
                    Suceso::SesionReanudada {
                        sesion_id: id,
                        huella: reclamada.clone(),
                    },
                )
            }
            None => {
                let id = id_sesion(&nonce, &reclamada, ahora);
                *ctx.sesion = Some(SesionGlobal::nueva(id.clone(), reclamada.clone()));
                (
                    id.clone(),
                    Suceso::SesionAbierta {
                        sesion_id: id,
                        huella: reclamada.clone(),
                    },
                )
            }
        };
        self.fase = Fase::Sesion {
            sesion_id: id,
            huella: reclamada.clone(),
        };
        // La última vez que se usó este par, para la lista de la UI.
        ctx.pares.usar(&reclamada, ahora);
        // AD-6: al abrir sesión, la ronda de tres sondas de reloj.
        let mut sal = Salida::new().con(suceso);
        let r = self.arrancar_reloj(ctx.ahora_ms);
        sal.mensajes.extend(r.mensajes);
        sal.sucesos.extend(r.sucesos);
        sal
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
                if ctx.sesion.as_ref().map(|s| s.sesion_id == id).unwrap_or(false) {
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
    ///
    /// §5: la sesión **no** se libera — se reserva al par que se cayó durante
    /// [`ESPERA_RECONEXION_S`] segundos, para que pueda volver sin PIN y sin
    /// empezar de cero. La sueltan el plazo (`caducar_espera`), `desactivar()` o
    /// una revocación, que son los tres caminos que ya cerrraban la sesión.
    pub fn conexion_cerrada(&mut self, ctx: &mut CtxDispositivo<'_>) -> Option<String> {
        match &self.fase {
            Fase::Sesion { sesion_id, huella } => {
                let id = sesion_id.clone();
                let h = huella.clone();
                if let Some(s) = ctx.sesion.as_mut() {
                    if s.sesion_id == id {
                        s.espera_hasta = Some(ctx.ahora + ESPERA_RECONEXION_S);
                    }
                }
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
    /// Epoch ms del mismo reloj: sella las sondas del reloj de sesión (AD-6).
    pub ahora_ms: i64,
}

#[derive(Debug, Default)]
pub struct RolDisenador {
    fase: Fase,
    /// Nombre y versión que declaró el dispositivo (para la etiqueta).
    pub nombre_dispositivo: String,
    pub version_dispositivo: String,
    /// Qué esperábamos de la conexión en curso.
    esperando_pin: bool,
    /// Ronda de sondas de reloj de la sesión (AD-6).
    reloj: RelojSesion,
    /// Estado del enlace una vez hubo sesión (contrato §5).
    enlace: Enlace,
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

    /// Offset y RTT de la sesión (AD-6), tal como los midió este extremo.
    pub fn reloj(&self) -> &RelojSesion {
        &self.reloj
    }

    /// Estado del enlace (contrato §5): vivo, reintentando o perdido.
    pub fn enlace(&self) -> &Enlace {
        &self.enlace
    }

    /// El socket se cayó teniendo sesión: se abre (o se mantiene) la ventana de
    /// reintento de 30 s de §5. Devuelve el suceso para la pantalla.
    pub fn conexion_caida(&mut self, ahora: i64) -> Salida {
        let id = match &self.enlace {
            Enlace::Vivo { sesion_id } => sesion_id.clone(),
            Enlace::Reintentando { sesion_id, .. } => sesion_id.clone(),
            Enlace::Perdido { sesion_id } => {
                // Ya venció: no se reabre solo. Hacen falta las acciones.
                return Salida::new().con(Suceso::EnlacePerdido {
                    sesion_id: sesion_id.clone(),
                });
            }
            Enlace::Inactivo => return Salida::new(),
        };
        let vence_en = match &self.enlace {
            // El plazo NO se renueva con cada intento: son 30 s contados desde
            // la caída (si no, un teléfono que acepta y suelta alargaría la
            // espera indefinidamente, que es justo lo que §5 prohíbe).
            Enlace::Reintentando { vence_en, .. } => *vence_en,
            _ => ahora + ESPERA_RECONEXION_S,
        };
        let intentos = match &self.enlace {
            Enlace::Reintentando { intentos, .. } => intentos + 1,
            _ => 1,
        };
        self.fase = Fase::Inicio;
        self.enlace = Enlace::Reintentando {
            sesion_id: id.clone(),
            vence_en,
            intentos,
        };
        Salida::new().con(Suceso::EnlaceReintentando {
            sesion_id: id,
            segundos: (vence_en - ahora).max(0),
        })
    }

    /// Latido del temporizador del shim: si el plazo venció, el enlace queda
    /// perdido y no se reintenta más solo (§5).
    pub fn revisar_enlace(&mut self, ahora: i64) -> Salida {
        match &self.enlace {
            Enlace::Reintentando {
                sesion_id,
                vence_en,
                ..
            } if ahora >= *vence_en => {
                let id = sesion_id.clone();
                self.enlace = Enlace::Perdido {
                    sesion_id: id.clone(),
                };
                self.fase = Fase::Inicio;
                Salida::new().con(Suceso::EnlacePerdido { sesion_id: id })
            }
            _ => Salida::new(),
        }
    }

    /// Acción explícita «reintentar»: ventana nueva de 30 s, con el mismo id de
    /// sesión (el par puede reanudarla si el teléfono aún la guarda).
    pub fn reintentar(&mut self, ahora: i64) -> Salida {
        let id = match self.enlace.sesion_id() {
            Some(id) => id.to_string(),
            None => return Salida::new(),
        };
        self.enlace = Enlace::Reintentando {
            sesion_id: id.clone(),
            vence_en: ahora + ESPERA_RECONEXION_S,
            intentos: 1,
        };
        self.fase = Fase::Inicio;
        Salida::new().con(Suceso::EnlaceReintentando {
            sesion_id: id,
            segundos: ESPERA_RECONEXION_S,
        })
    }

    /// Acción explícita «abortar»: se deja de esperar. La pantalla se queda sin
    /// enlace y el humano decide cuándo volver a conectar.
    pub fn abortar(&mut self) -> Salida {
        self.fase = Fase::Inicio;
        self.enlace = Enlace::Inactivo;
        self.reloj.reiniciar();
        Salida::new().con(Suceso::Aviso {
            texto: "enlace abortado desde el diseñador".into(),
        })
    }

    /// Arranca una ronda de sondas (al abrir sesión; 2.5 lo repite al empezar
    /// streaming, contrato §4).
    fn arrancar_reloj(&mut self, ahora_ms: i64) -> Salida {
        self.reloj.reiniciar();
        match self.reloj.siguiente_sonda(ahora_ms) {
            Some(s) => Salida::new().msg(Mensaje::SondaReloj(SondaReloj { t1: s.t1 })),
            None => Salida::new(),
        }
    }

    fn on_respuesta_reloj(&mut self, r: RespuestaReloj, ahora_ms: i64) -> Salida {
        let (v, siguiente) = self.reloj.recibir(r.t1, r.t2, r.t3, ahora_ms);
        let mut s = Salida::new();
        if v == Veredicto::Tomada {
            s = s.con(Suceso::RelojMedido {
                desfase_ms: self.reloj.desfase_ms(),
                rtt_ms: self.reloj.rtt_ms(),
                muestras: self.reloj.muestras(),
            });
        }
        if let Some(sonda) = siguiente {
            s = s.msg(Mensaje::SondaReloj(SondaReloj { t1: sonda.t1 }));
        }
        s
    }

    pub fn tratar(&mut self, entrada: Entrada, ctx: &mut CtxDisenador<'_>) -> Salida {
        let canal = entrada.canal;
        match entrada.mensaje {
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
            // AD-6: los dos extremos miden y los dos contestan — pero sólo
            // dentro de la sesión, igual que el teléfono: antes de saber con
            // quién se habla no se contesta nada.
            Mensaje::SondaReloj(s) => {
                if !matches!(self.fase, Fase::Sesion { .. }) {
                    return Salida::new();
                }
                let ahora = ctx.ahora_ms;
                Salida::new().msg(Mensaje::RespuestaReloj(RespuestaReloj {
                    t1: s.t1,
                    t2: ahora,
                    t3: ahora,
                }))
            }
            Mensaje::RespuestaReloj(r) => self.on_respuesta_reloj(r, ctx.ahora_ms),
            // Relleno del banco de carga: se cuenta fuera (el medidor de ritmo
            // del shim) y aquí no decide nada.
            Mensaje::Relleno(_) => Salida::new(),
            // 2.5: `session_progress` lo consume el armazón (la pantalla), igual
            // que el relleno del banco. No toca las fases ni la sesión: es un
            // informe periódico, y si se tratara como «mensaje inesperado» una
            // emisión en curso cortaría el canal cada segundo. Fuera de sesión
            // se ignora en silencio, como las sondas de reloj de arriba: antes de
            // saber con quién se habla no se contesta nada.
            Mensaje::ProgresoSesion(_) => Salida::new(),
            // 3.2: los acuses del Fichero (`file_ready`, `panel_decision`) los
            // **manda el teléfono**: al diseñador le llegan y se resuelven en el
            // armazón antes de esta máquina (`canal_cliente.rs`). Aquí se dejan
            // pasar sin cortar: cerrar por un acuse tiraría una sesión viva.
            Mensaje::FileReady(_) | Mensaje::PanelDecision(_) => Salida::new(),
            // 4.3: los lotes de Telemetría y las instantáneas los **manda el
            // teléfono** (el anillo drena y el Timer lo envía): al diseñador le
            // llegan y los consume el armazón (`canal_cliente.rs`, señal
            // `tel_lote`/`snapshot_recibida`). Igual que los acuses: se dejan
            // pasar sin cortar — cerrar por un lote tiraría una sesión viva
            // (pasado real en la verificación de la 4.3: el primer lote
            // mataba la sesión y sólo llegaba uno).
            Mensaje::TelLote(_) | Mensaje::Snapshot(_) => Salida::new(),
            // Y los del otro sentido (`file_push`, `file_trozo`, `session_start`)
            // los manda ESTE extremo: recibirlos es un emisor confundido y es
            // `protocolo`. Antes se dejaban pasar con los acuses y así se perdió
            // la guarda de dirección sin que ninguna prueba la echara de menos.
            // No se enumeran: caen en `otro`, que es exactamente «protocolo y
            // cerrar», el mismo trato que cualquier mensaje que no toca aquí.
            otro => Salida::new()
                .con(Suceso::Rechazo {
                    motivo: Motivo::Protocolo,
                    detalle: format!(
                        "mensaje inesperado ({otro:?}) por el canal {}",
                        canal.nombre()
                    ),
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
        // §5: si el teléfono nos reservó la sesión de antes, se adopta SU id
        // (nuestro id sale del nonce y no puede coincidir: el nonce es nuevo).
        //
        // Si veníamos de `Reintentando` y el teléfono **no** ofreció reanudar,
        // el enlace volvió pero la sesión del teléfono ya no existe. No se
        // miente diciendo `enlace_perdido` —el cable está vivo y hay sesión—,
        // pero tampoco se deja pasar: se avisa de que lo que había antes se
        // perdió, que es lo que el humano necesita saber para no leer la tanda
        // nueva como la de antes.
        let previa_al_reintentar = match &self.enlace {
            Enlace::Reintentando { sesion_id, .. } => Some(sesion_id.clone()),
            _ => None,
        };
        let (id, suceso) = match c.reanudar_sesion.clone() {
            Some(id) => (
                id.clone(),
                Suceso::SesionReanudada {
                    sesion_id: id,
                    huella: huella.clone(),
                },
            ),
            None => {
                let id = id_sesion(&c.nonce, &ctx.claves.huella(), ctx.ahora);
                (
                    id.clone(),
                    Suceso::SesionAbierta {
                        sesion_id: id,
                        huella: huella.clone(),
                    },
                )
            }
        };
        self.fase = Fase::Sesion {
            sesion_id: id.clone(),
            huella,
        };
        self.enlace = Enlace::Vivo {
            sesion_id: id,
        };
        // AD-6: tres sondas al abrir sesión (y otra ronda al empezar streaming).
        let mut sal = Salida::new()
            .msg(Mensaje::AuthResponde(AuthResponde {
                huella: ctx.claves.huella(),
                firma,
            }))
            .con(suceso);
        if let Some(anterior) = previa_al_reintentar.filter(|_| c.reanudar_sesion.is_none()) {
            sal = sal.con(Suceso::Aviso {
                texto: format!(
                    "el teléfono no guardó la sesión {anterior}: se abre una sesión nueva"
                ),
            });
        }
        let r = self.arrancar_reloj(ctx.ahora_ms);
        sal.mensajes.extend(r.mensajes);
        sal.sucesos.extend(r.sucesos);
        sal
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
    use crate::enlace::canal::emision::SONDAS;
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
        sesion: Option<SesionGlobal>,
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
            let s = rz.tratar(m.clone().into(), zx);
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
            ahora_ms: AH * 1000,
            ventana_pin: &mut e.ventana,
            sesion: &mut e.sesion,
        };
        let mut zx = CtxDisenador {
            claves: &e.cz,
            pares: &mut e.pz,
            nombre: "despacho",
            version: "0.1",
            ahora: AH,
            ahora_ms: AH * 1000,
        };

        // Saludo: el teléfono aún no conoce al diseñador, no retas nada.
        let h = Mensaje::Hello(rz.hello(&zx));
        let s = rd.tratar(Entrada::from(h), &mut dx);
        assert!(s.mensajes.is_empty() && !s.cerrar, "saludo sin emparejar no retas");

        // pair_begin con PIN: pair_ok (con la clave del teléfono) y reto.
        let pb = Mensaje::PairBegin(rz.pair_begin(&zx, PIN));
        let s = rd.tratar(Entrada::from(pb), &mut dx);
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
        let s = rd.tratar(Mensaje::AuthResponde(r).into(), &mut dx);
        let id = match &s.sucesos[..] {
            [Suceso::SesionAbierta { sesion_id, huella }] => {
                assert_eq!(huella, &e.cz.huella());
                sesion_id.clone()
            }
            otros => panic!("sucesos inesperados: {otros:?}"),
        };
        assert_eq!(
            dx.sesion.as_ref().map(|s| (s.sesion_id.clone(), s.huella.clone())),
            Some((id.clone(), e.cz.huella()))
        );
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
            ahora_ms: AH * 1000,
            ventana_pin: &mut e.ventana,
            sesion: &mut e.sesion,
        };
        let mut zx = CtxDisenador {
            claves: &e.cz,
            pares: &mut e.pz,
            nombre: "despacho",
            version: "0.1",
            ahora: AH,
            ahora_ms: AH * 1000,
        };
        rd.tratar(Mensaje::Hello(rz.hello(&zx)).into(), &mut dx);
        let s = rd.tratar(Mensaje::PairBegin(rz.pair_begin(&zx, PIN)).into(), &mut dx);
        paso_disenador(&mut rz, &mut zx, &s.mensajes);

        // Conexión nueva (otra máquina, mismo teléfono y mismo almacén).
        let mut rd2 = RolDispositivo::nuevo();
        let h = Mensaje::Hello(rz.hello(&zx));
        let s = rd2.tratar(Entrada::from(h), &mut dx);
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
        let s = rz.tratar(Mensaje::AuthChallenge(ch).into(), &mut zx);
        let s = rd2.tratar(Mensaje::AuthResponde(respuesta(&s.mensajes)).into(), &mut dx);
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
            ahora_ms: AH * 1000,
        };
        let mut rd = RolDispositivo::nuevo();
        let mut dx = CtxDispositivo {
            claves: &e.cd,
            pares: &mut e.pd,
            nombre: "epo2",
            version_navius: "1.0.17",
            ahora: AH,
            ahora_ms: AH * 1000,
            ventana_pin: &mut e.ventana,
            sesion: &mut e.sesion,
        };
        rd.tratar(Mensaje::Hello(rz.hello(&zx)).into(), &mut dx);
        let s = rd.tratar(Mensaje::PairBegin(rz.pair_begin(&zx, PIN)).into(), &mut dx);
        let r = respuesta(&paso_disenador(&mut rz, &mut zx, &s.mensajes));
        rd.tratar(Mensaje::AuthResponde(r).into(), &mut dx);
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
        let s = rd2.tratar(Entrada::from(h2), &mut dx);
        let ch = desafio(&s.mensajes);
        let canon = canon_autenticacion(&e.cd.huella(), &huella2, &ch.nonce);
        let r2 = AuthResponde {
            huella: huella2.clone(),
            firma: cz2.firmar(&canon),
        };
        let s = rd2.tratar(Mensaje::AuthResponde(r2).into(), &mut dx);
        assert_eq!(error_de(&s.mensajes), CodigoError::busy);
        assert!(s
            .mensajes
            .iter()
            .any(|m| matches!(m, Mensaje::Error(e2) if e2.sesion_en_curso.is_some())));
        // La sesión del primero intacta.
        assert_eq!(dx.sesion.as_ref().unwrap().huella, e.cz.huella());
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
            ahora_ms: AH * 1000,
            ventana_pin: &mut e.ventana,
            sesion: &mut e.sesion,
        };
        let mut zx = CtxDisenador {
            claves: &e.cz,
            pares: &mut e.pz,
            nombre: "despacho",
            version: "0.1",
            ahora: AH,
            ahora_ms: AH * 1000,
        };
        rd.tratar(Mensaje::Hello(rz.hello(&zx)).into(), &mut dx);
        let s = rd.tratar(Mensaje::PairBegin(rz.pair_begin(&zx, PIN)).into(), &mut dx);
        let r = respuesta(&paso_disenador(&mut rz, &mut zx, &s.mensajes));
        rd.tratar(Mensaje::AuthResponde(r).into(), &mut dx);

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
            ahora_ms: AH * 1000,
            ventana_pin: &mut e.ventana,
            sesion: &mut e.sesion,
        };
        let zx = CtxDisenador {
            claves: &e.cz,
            pares: &mut e.pz,
            nombre: "despacho",
            version: "0.1",
            ahora: AH,
            ahora_ms: AH * 1000,
        };
        rd.tratar(Mensaje::Hello(rz.hello(&zx)).into(), &mut dx);
        let malo = Mensaje::PairBegin(rz.pair_begin(&zx, "999999"));
        let s = rd.tratar(Entrada::from(malo), &mut dx);
        assert_eq!(rechazo_de(&s.mensajes), CodigoError::pin_malo);
        // Segundo intento con el PIN correcto: sin ventana.
        let bueno = Mensaje::PairBegin(rz.pair_begin(&zx, PIN));
        let s = rd.tratar(Entrada::from(bueno), &mut dx);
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
            ahora_ms: AH * 1000,
            ventana_pin: &mut e.ventana,
            sesion: &mut e.sesion,
        };
        let zx = CtxDisenador {
            claves: &e.cz,
            pares: &mut e.pz,
            nombre: "despacho",
            version: "0.1",
            ahora: AH,
            ahora_ms: AH * 1000,
        };
        let s = rd.tratar(Mensaje::PairBegin(rz.pair_begin(&zx, PIN)).into(), &mut dx);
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
            ahora_ms: AH * 1000,
            ventana_pin: &mut e.ventana,
            sesion: &mut e.sesion,
        };
        let s = rd.tratar(Mensaje::PairBegin(pb).into(), &mut dx);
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
            ahora_ms: AH * 1000,
            ventana_pin: &mut e.ventana,
            sesion: &mut e.sesion,
        };
        let zx = CtxDisenador {
            claves: &e.cz,
            pares: &mut e.pz,
            nombre: "despacho",
            version: "0.1",
            ahora: AH,
            ahora_ms: AH * 1000,
        };
        rd.tratar(Mensaje::Hello(rz.hello(&zx)).into(), &mut dx);
        let s = rd.tratar(Mensaje::PairBegin(rz.pair_begin(&zx, PIN)).into(), &mut dx);
        let ch = desafio(&s.mensajes);
        // La firma la calcula sobre otro nonce (el del reto no).
        let canon = canon_autenticacion(&e.cd.huella(), &e.cz.huella(), "OtroNonce");
        let r = AuthResponde {
            huella: e.cz.huella(),
            firma: e.cz.firmar(&canon),
        };
        let s = rd.tratar(Mensaje::AuthResponde(r).into(), &mut dx);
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
            ahora_ms: AH * 1000,
        };
        // intermediario: retar con la huella correcta y una firma de otra clave
        let intruso = ParClaves::generar();
        let canon = canon_autenticacion(&e.cd.huella(), &e.cz.huella(), "AAEC");
        let ajeno = AuthChallenge {
            nonce: "AAEC".into(),
            reanudar_sesion: None,
            huella_dispositivo: e.cd.huella(),
            firma_dispositivo: intruso.firmar(&canon),
        };
        let s = rz.tratar(Mensaje::AuthChallenge(ajeno).into(), &mut zx);
        assert!(s.mensajes.is_empty(), "no se firma nada verificado a medias");
        assert!(s.cerrar);

        // Caso distinto: reto de un dispositivo con el que no hay par.
        let desconocido = AuthChallenge {
            nonce: "AAEC".into(),
            reanudar_sesion: None,
            huella_dispositivo: ParClaves::generar().huella(),
            firma_dispositivo: b64(&[0u8; 64]),
        };
        let s = rz.tratar(Mensaje::AuthChallenge(desconocido).into(), &mut zx);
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
            ahora_ms: AH * 1000,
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
        let s = rd.tratar(Mensaje::Hello(h).into(), &mut dx);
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
            ahora_ms: AH * 1000,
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
        let s = rd.tratar(Mensaje::Hello(h).into(), &mut dx);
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
            ahora_ms: AH * 1000,
            ventana_pin: &mut e.ventana,
            sesion: &mut e.sesion,
        };
        let zx = CtxDisenador {
            claves: &e.cz,
            pares: &mut e.pz,
            nombre: "despacho",
            version: "0.1",
            ahora: AH,
            ahora_ms: AH * 1000,
        };
        rd.tratar(Mensaje::Hello(rz.hello(&zx)).into(), &mut dx);
        let s = rd.tratar(Mensaje::PairBegin(rz.pair_begin(&zx, PIN)).into(), &mut dx);
        let ch = desafio(&s.mensajes);
        let impostor = ParClaves::generar();
        let canon = canon_autenticacion(&e.cd.huella(), &impostor.huella(), &ch.nonce);
        let r = AuthResponde {
            huella: impostor.huella(),
            firma: impostor.firmar(&canon),
        };
        let s = rd.tratar(Mensaje::AuthResponde(r).into(), &mut dx);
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
            ahora_ms: AH * 1000,
            ventana_pin: &mut e.ventana,
            sesion: &mut e.sesion,
        };
        let r = AuthResponde {
            huella: "a".repeat(64),
            firma: b64(&[0u8; 64]),
        };
        let s = rd.tratar(Mensaje::AuthResponde(r).into(), &mut dx);
        assert_eq!(error_de(&s.mensajes), CodigoError::protocolo);
        assert!(s.cerrar);
    }

    /// La caída del socket libera la sesión global (si no, el teléfono quedaría
    /// «ocupado» para siempre tras un portazo).
    #[test]
    fn caida_del_socket_reserva_la_sesion() {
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
            ahora_ms: AH * 1000,
            ventana_pin: &mut e.ventana,
            sesion: &mut e.sesion,
        };
        let mut zx = CtxDisenador {
            claves: &e.cz,
            pares: &mut e.pz,
            nombre: "despacho",
            version: "0.1",
            ahora: AH,
            ahora_ms: AH * 1000,
        };
        rd.tratar(Mensaje::Hello(rz.hello(&zx)).into(), &mut dx);
        let s = rd.tratar(Mensaje::PairBegin(rz.pair_begin(&zx, PIN)).into(), &mut dx);
        let r = respuesta(&paso_disenador(&mut rz, &mut zx, &s.mensajes));
        rd.tratar(Mensaje::AuthResponde(r).into(), &mut dx);
        assert!(dx.sesion.is_some());
        // §5: la caída NO libera la sesión; la deja reservada al mismo par
        // durante 30 s para que pueda volver sin PIN. Ver las pruebas de la
        // espera, más abajo.
        let cayo = rd.conexion_cerrada(&mut dx);
        assert_eq!(cayo.as_deref(), Some(e.cz.huella().as_str()));
        let reservada = dx.sesion.as_ref().expect("la sesión sigue reservada");
        assert!(reservada.reservada(), "y marcada como en espera");
        assert_eq!(reservada.espera_hasta, Some(AH + ESPERA_RECONEXION_S));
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
            ahora_ms: AH * 1000,
            ventana_pin: ven,
            sesion: ses,
        };
        let (cz, pz) = (&e.cz, &mut e.pz);
        let mut zx = CtxDisenador { claves: cz, pares: pz, nombre: "despacho", version: "0.1", ahora: AH, ahora_ms: AH * 1000 };

        rd.tratar(Mensaje::Hello(rz.hello(&zx)).into(), &mut dx);
        let s = rd.tratar(Entrada::from(Mensaje::EstadoReq), &mut dx);
        match &s.mensajes[0] {
            Mensaje::Estado(est) => {
                assert_eq!(est.pin_vigente_s, 0, "sin sesión no se enseña la ventana");
                assert!(est.escuchando, "eso sí es inocuo y la UI lo necesita");
            }
            otro => panic!("se esperaba estado, llegó {otro:?}"),
        }

        // Con sesión abierta y ventana vuelta a abrir, el diseñador autentificado
        // sí ve la cuenta atrás.
        let s = rd.tratar(Mensaje::PairBegin(rz.pair_begin(&zx, PIN)).into(), &mut dx);
        let r = respuesta(&paso_disenador(&mut rz, &mut zx, &s.mensajes));
        rd.tratar(Mensaje::AuthResponde(r).into(), &mut dx);
        assert!(dx.sesion.is_some(), "con la sesión hecha");
        *dx.ventana_pin = Some((PIN.into(), AH + 60));
        let s = rd.tratar(Entrada::from(Mensaje::EstadoReq), &mut dx);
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
            ahora_ms: AH * 1000,
            ventana_pin: ven,
            sesion: ses,
        };
        let (cz, pz) = (&e.cz, &mut e.pz);
        let zx = CtxDisenador { claves: cz, pares: pz, nombre: "despacho", version: "0.1", ahora: AH, ahora_ms: AH * 1000 };

        rd.tratar(Mensaje::Hello(rz.hello(&zx)).into(), &mut dx);
        let basura = Mensaje::PairBegin(PairBegin {
            nombre: "alimaña".into(),
            huella_pub: e.cz.huella(),
            pin: "000000".into(),
            clave_pub: "no-es-base64-de-32-bytes".into(),
        });
        let s = rd.tratar(Entrada::from(basura), &mut dx);
        assert!(s.cerrar, "un pair_begin inválido es error de protocolo: se cierra");
        assert!(
            matches!(&s.mensajes[0], Mensaje::Error(e) if e.code == CodigoError::protocolo),
            "se esperaba error{{protocolo}}, llegó {:?}",
            s.mensajes
        );
        assert!(dx.ventana_pin.is_some(), "la ventana sigue intacta");

        // Y el intento de verdad, con la ventana intacta, sigue funcionando.
        let s = rd.tratar(Mensaje::PairBegin(rz.pair_begin(&zx, PIN)).into(), &mut dx);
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
            ahora_ms: AH * 1000,
            ventana_pin: ven,
            sesion: ses,
        };
        let (cz, pz) = (&e.cz, &mut e.pz);
        let mut zx = CtxDisenador { claves: cz, pares: pz, nombre: "despacho", version: "0.1", ahora: AH, ahora_ms: AH * 1000 };

        rd.tratar(Mensaje::Hello(rz.hello(&zx)).into(), &mut dx);
        let s = rd.tratar(Mensaje::PairBegin(rz.pair_begin(&zx, PIN)).into(), &mut dx);
        let r = respuesta(&paso_disenador(&mut rz, &mut zx, &s.mensajes));
        rd.tratar(Mensaje::AuthResponde(r).into(), &mut dx);
        // Sesión abierta. Otro `hello`, el mismo de antes: ni reto ni nada.
        let s = rd.tratar(Mensaje::Hello(rz.hello(&zx)).into(), &mut dx);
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
            ahora_ms: AH * 1000,
            ventana_pin: ven,
            sesion: ses,
        };
        let (cz, pz) = (&e.cz, &mut e.pz);
        let mut zx = CtxDisenador { claves: cz, pares: pz, nombre: "despacho", version: "0.1", ahora: AH, ahora_ms: AH * 1000 };

        rd.tratar(Mensaje::Hello(rz.hello(&zx)).into(), &mut dx);
        let s = rd.tratar(Mensaje::PairBegin(rz.pair_begin(&zx, PIN)).into(), &mut dx);
        let r = respuesta(&paso_disenador(&mut rz, &mut zx, &s.mensajes));
        rd.tratar(Mensaje::AuthResponde(r).into(), &mut dx);
        assert!(dx.sesion.is_some(), "primera conexión en sesión");

        // Segunda conexión (otro rol), el mismo diseñador emparejado: la firma
        // es válida y aun así no entra.
        let mut rd2 = RolDispositivo::nuevo();
        let s = rd2.tratar(Mensaje::Hello(rz.hello(&zx)).into(), &mut dx);
        let ch = desafio(&s.mensajes);
        let firma = e.cz.firmar(&canon_autenticacion(&e.cd.huella(), &e.cz.huella(), &ch.nonce));
        let s = rd2.tratar(
            Mensaje::AuthResponde(AuthResponde { huella: e.cz.huella(), firma }).into(),
            &mut dx,
        );
        assert_eq!(
            error_de(&s.mensajes),
            CodigoError::busy,
            "la misma clave por dos conexiones no abre una segunda sesión"
        );
        assert!(s.sucesos.is_empty(), "y no anuncia sesión ninguna");
    }



    // ─── Spec 2.4: la espera de 30 s y la reanudación de la misma sesión ──────

    /// Abre una sesión de verdad (PIN, par_ok, reto, firma) y devuelve el id.
    /// Deja el `Esc` con el par dado de alta y la ventana consumida.
    fn sesion_abierta(e: &mut Esc) -> (RolDispositivo, RolDisenador, String) {
        e.abrir_ventana();
        let mut rd = RolDispositivo::nuevo();
        let mut rz = RolDisenador::nuevo();
        let (cd, cz) = (&e.cd, &e.cz);
        let (pd, pz) = (&mut e.pd, &mut e.pz);
        let (ven, ses) = (&mut e.ventana, &mut e.sesion);
        let mut dx = CtxDispositivo {
            claves: cd,
            pares: pd,
            nombre: "epo2",
            version_navius: "1.0.17",
            ahora: AH,
            ahora_ms: AH * 1000,
            ventana_pin: ven,
            sesion: ses,
        };
        let mut zx = CtxDisenador {
            claves: cz,
            pares: pz,
            nombre: "despacho",
            version: "0.1",
            ahora: AH,
            ahora_ms: AH * 1000,
        };
        rd.tratar(Mensaje::Hello(rz.hello(&zx)).into(), &mut dx);
        let s = rd.tratar(Mensaje::PairBegin(rz.pair_begin(&zx, PIN)).into(), &mut dx);
        let r = respuesta(&paso_disenador(&mut rz, &mut zx, &s.mensajes));
        let s = rd.tratar(Mensaje::AuthResponde(r).into(), &mut dx);
        let id = match &s.sucesos[..] {
            [Suceso::SesionAbierta { sesion_id, .. }] => sesion_id.clone(),
            otros => panic!("sucesos inesperados: {otros:?}"),
        };
        (rd, rz, id)
    }

    /// §5: el enlace cae y el mismo par vuelve en menos de 30 s. Reanuda la
    /// MISMA sesión (mismo id) sin PIN, y el diseñador se entera (el reto le
    /// dice qué sesión le reservan).
    #[test]
    fn el_mismo_par_reanuda_la_misma_sesion_sin_pin() {
        let mut e = Esc::nuevo();
        // `Esc` no puede prestar dos veces lo mismo: la sesión se hace con un
        // contexto y luego se cierra con otro (es lo que hace el shim real).
        let (mut rd, mut rz, id) = sesion_abierta(&mut e);
        {
            let (cd, pd) = (&e.cd, &mut e.pd);
            let (ven, ses) = (&mut e.ventana, &mut e.sesion);
            let mut dx = CtxDispositivo {
                claves: cd,
                pares: pd,
                nombre: "epo2",
                version_navius: "1.0.17",
                ahora: AH,
                ahora_ms: AH * 1000,
                ventana_pin: ven,
                sesion: ses,
            };
            // Portazo. La sesión queda reservada, no liberada.
            assert_eq!(rd.conexion_cerrada(&mut dx).as_deref(), Some(e.cz.huella().as_str()));
            let s = dx.sesion.as_ref().expect("reservada");
            assert_eq!(s.sesion_id, id);
            assert_eq!(s.espera_hasta, Some(AH + ESPERA_RECONEXION_S));
        }

        // Nueve segundos después, el mismo diseñador (misma clave) vuelve: ni
        // ventana de PIN ni PIN. En su `hello` va su huella, que es lo único
        // que hace falta (§2.4).
        let mut rd2 = RolDispositivo::nuevo();
        let (cd, pd) = (&e.cd, &mut e.pd);
        let (ven, ses) = (&mut e.ventana, &mut e.sesion);
        let mut dx = CtxDispositivo {
            claves: cd,
            pares: pd,
            nombre: "epo2",
            version_navius: "1.0.17",
            ahora: AH + 9,
            ahora_ms: (AH + 9) * 1000,
            ventana_pin: ven,
            sesion: ses,
        };
        let (cz, pz) = (&e.cz, &mut e.pz);
        let mut zx = CtxDisenador {
            claves: cz,
            pares: pz,
            nombre: "despacho",
            version: "0.1",
            ahora: AH + 9,
            ahora_ms: (AH + 9) * 1000,
        };
        let s = rd2.tratar(Mensaje::Hello(rz.hello(&zx)).into(), &mut dx);
        let ch = desafio(&s.mensajes);
        assert_eq!(
            ch.reanudar_sesion.as_deref(),
            Some(id.as_str()),
            "el teléfono dice qué sesión le reserva (el diseñador no puede adivinarla)"
        );
        assert!(dx.ventana_pin.is_none(), "sin PIN: la huella ya estaba fijada");

        // El diseñador adopta ese id en vez de inventarse otro.
        let s = rz.tratar(Mensaje::AuthChallenge(ch).into(), &mut zx);
        assert_eq!(rz.sesion(), Some(id.as_str()), "mismo id en el diseñador");
        let r = respuesta(&s.mensajes);
        let s = rd2.tratar(Mensaje::AuthResponde(r).into(), &mut dx);
        match &s.sucesos[..] {
            [Suceso::SesionReanudada { sesion_id, huella }] => {
                assert_eq!(sesion_id, &id, "reanuda LA MISMA sesión");
                assert_eq!(huella, &e.cz.huella());
            }
            otros => panic!("se esperaba SesionReanudada, llegó {otros:?}"),
        }
        let s = dx.sesion.as_ref().expect("sigue la misma sesión");
        assert_eq!(s.sesion_id, id);
        assert!(!s.reservada(), "y ya no está en espera: el par está vivo");
        assert_eq!(rd2.sesion(), Some(id.as_str()));
    }

    /// §5: mientras la reserva vive, otro par recibe `busy`; al vencer los 30 s
    /// la sesión queda libre y el otro puede entrar. Ningún extremo espera
    /// indefinido.
    #[test]
    fn la_reserva_de_30_s_retiene_la_sesion_y_luego_la_suelta() {
        let mut e = Esc::nuevo();
        let (mut rd, _rz, id) = sesion_abierta(&mut e);
        // Un segundo par legítimo, emparejado de antes.
        let cz2 = ParClaves::generar();
        let huella2 = cz2.huella();
        e.pd.dar_alta("otro", &huella2, &cz2.clave_pub_b64(), AH);
        {
            let (cd, pd) = (&e.cd, &mut e.pd);
            let (ven, ses) = (&mut e.ventana, &mut e.sesion);
            let mut dx = CtxDispositivo {
                claves: cd,
                pares: pd,
                nombre: "epo2",
                version_navius: "1.0.17",
                ahora: AH,
                ahora_ms: AH * 1000,
                ventana_pin: ven,
                sesion: ses,
            };
            rd.conexion_cerrada(&mut dx);
        }

        // 10 s después: la sesión sigue reservada y el otro se queda fuera.
        let mut rd2 = RolDispositivo::nuevo();
        {
            let (cd, pd) = (&e.cd, &mut e.pd);
            let (ven, ses) = (&mut e.ventana, &mut e.sesion);
            let mut dx = CtxDispositivo {
                claves: cd,
                pares: pd,
                nombre: "epo2",
                version_navius: "1.0.17",
                ahora: AH + 10,
                ahora_ms: (AH + 10) * 1000,
                ventana_pin: ven,
                sesion: ses,
            };
            let h2 = Hello {
                canal_version: VERSION_CANAL.into(),
                producto: "route-designer".into(),
                version: "0.1".into(),
                dispositivo_id: "otro".into(),
                ts: (AH + 10) * 1000,
                huella_disenador: huella2.clone(),
            };
            let s = rd2.tratar(Mensaje::Hello(h2).into(), &mut dx);
            let ch = desafio(&s.mensajes);
            assert!(ch.reanudar_sesion.is_none(), "esa sesión no es suya");
            let firma = cz2.firmar(&canon_autenticacion(&e.cd.huella(), &huella2, &ch.nonce));
            let s = rd2.tratar(
                Mensaje::AuthResponde(AuthResponde { huella: huella2.clone(), firma }).into(),
                &mut dx,
            );
            assert_eq!(error_de(&s.mensajes), CodigoError::busy);
            assert!(s
                .mensajes
                .iter()
                .any(|m| matches!(m, Mensaje::Error(e2) if e2.sesion_en_curso.as_deref() == Some(id.as_str()))));
        }

        // A los 30 s justos, la reserva está vencida: el que llega la suelta sin
        // ceremonia y entra. (El aviso se da en la misma salida.)
        let mut rd3 = RolDispositivo::nuevo();
        let (cd, pd) = (&e.cd, &mut e.pd);
        let (ven, ses) = (&mut e.ventana, &mut e.sesion);
        let mut dx = CtxDispositivo {
            claves: cd,
            pares: pd,
            nombre: "epo2",
            version_navius: "1.0.17",
            ahora: AH + ESPERA_RECONEXION_S,
            ahora_ms: (AH + ESPERA_RECONEXION_S) * 1000,
            ventana_pin: ven,
            sesion: ses,
        };
        let h2 = Hello {
            canal_version: VERSION_CANAL.into(),
            producto: "route-designer".into(),
            version: "0.1".into(),
            dispositivo_id: "otro".into(),
            ts: (AH + ESPERA_RECONEXION_S) * 1000,
            huella_disenador: huella2.clone(),
        };
        let s = rd3.tratar(Mensaje::Hello(h2).into(), &mut dx);
        assert!(
            s.sucesos
                .iter()
                .any(|x| matches!(x, Suceso::EsperaVencida { huella } if huella == &e.cz.huella())),
            "se avisa de que la reserva venció: {:?}",
            s.sucesos
        );
        let ch = desafio(&s.mensajes);
        let firma = cz2.firmar(&canon_autenticacion(&e.cd.huella(), &huella2, &ch.nonce));
        let s = rd3.tratar(
            Mensaje::AuthResponde(AuthResponde { huella: huella2.clone(), firma }).into(),
            &mut dx,
        );
        match &s.sucesos[..] {
            [Suceso::SesionAbierta { sesion_id, huella }] => {
                assert_eq!(huella, &huella2);
                assert_ne!(sesion_id, &id, "es una sesión nueva, no la del par caído");
            }
            otros => panic!("se esperaba sesión nueva, llegó {otros:?}"),
        }
    }

    // ─── Spec 2.4: reloj de sesión (AD-6) ────────────────────────────────────

    fn sonda_de(msjs: &[Mensaje]) -> SondaReloj {
        msjs.iter()
            .find_map(|m| match m {
                Mensaje::SondaReloj(s) => Some(s.clone()),
                _ => None,
            })
            .expect("se esperaba una clock_probe")
    }

    /// Al abrir sesión sale la primera sonda sola; tres respuestas dejan offset
    /// y RTT de la sesión, y una que llega tarde no entra en la media.
    #[test]
    fn el_telefono_mide_offset_y_rtt_con_tres_sondas() {
        let mut e = Esc::nuevo();
        e.abrir_ventana();
        let mut rd = RolDispositivo::nuevo();
        let (cd, pd) = (&e.cd, &mut e.pd);
        let (ven, ses) = (&mut e.ventana, &mut e.sesion);
        let mut dx = CtxDispositivo {
            claves: cd,
            pares: pd,
            nombre: "epo2",
            version_navius: "1.0.17",
            ahora: AH,
            ahora_ms: AH * 1000,
            ventana_pin: ven,
            sesion: ses,
        };
        let (cz, pz) = (&e.cz, &mut e.pz);
        let mut rz = RolDisenador::nuevo();
        let mut zx = CtxDisenador {
            claves: cz,
            pares: pz,
            nombre: "despacho",
            version: "0.1",
            ahora: AH,
            ahora_ms: AH * 1000,
        };
        rd.tratar(Mensaje::Hello(rz.hello(&zx)).into(), &mut dx);
        let s = rd.tratar(Mensaje::PairBegin(rz.pair_begin(&zx, PIN)).into(), &mut dx);
        let r = respuesta(&paso_disenador(&mut rz, &mut zx, &s.mensajes));
        let s = rd.tratar(Mensaje::AuthResponde(r).into(), &mut dx);
        // AD-6: la ronda empieza en cuanto hay sesión, sin que nadie la pida.
        let mut pendiente = Some(sonda_de(&s.mensajes));

        let mut medidas = 0;
        for rtt in [20i64, 6, 30] {
            let sonda = pendiente.expect("toca sonda");
            dx.ahora_ms += rtt;
            let t2 = sonda.t1 + 100 + rtt / 2; // el otro va 100 ms por delante
            let t3 = t2 + 1; // tardó 1 ms en contestar
            let sal = rd.tratar(
                Mensaje::RespuestaReloj(RespuestaReloj { t1: sonda.t1, t2, t3 }).into(),
                &mut dx,
            );
            assert!(
                sal.sucesos
                    .iter()
                    .any(|x| matches!(x, Suceso::RelojMedido { .. })),
                "cada respuesta buena publica medida: {:?}",
                sal.sucesos
            );
            medidas += 1;
            pendiente = sal.mensajes.iter().find_map(|m| match m {
                Mensaje::SondaReloj(s) => Some(s.clone()),
                _ => None,
            });
        }
        assert_eq!(medidas, SONDAS);
        assert!(pendiente.is_none(), "tres y se acaba la ronda");
        assert_eq!(rd.reloj().muestras(), SONDAS);
        assert!(rd.reloj().completa());
        // La de menor RTT (6 ms, que con el 1 de proceso son 5) es la de la
        // sesión.
        assert_eq!(rd.reloj().rtt_ms(), 5);
        assert!((rd.reloj().desfase_ms() - 100).abs() <= 1, "{}", rd.reloj().desfase_ms());

        // Una respuesta que ya no encaja no toca la media ni pide nada.
        let sal = rd.tratar(
            Mensaje::RespuestaReloj(RespuestaReloj { t1: 1, t2: 0, t3: 0 }).into(),
            &mut dx,
        );
        assert!(sal.mensajes.is_empty() && sal.sucesos.is_empty());
        assert_eq!(rd.reloj().muestras(), SONDAS);
        assert_eq!(rd.reloj().rtt_ms(), 5);
    }

    /// Fuera de sesión, una sonda se ignora en silencio: contestarla sería
    /// hablar antes de saber con quién, y cortar por ella convertiría un
    /// retraso de la red en una caída.
    #[test]
    fn una_sonda_fuera_de_sesion_se_ignora_sin_cerrar() {
        let mut e = Esc::nuevo();
        let mut rd = RolDispositivo::nuevo();
        let (cd, pd) = (&e.cd, &mut e.pd);
        let (ven, ses) = (&mut e.ventana, &mut e.sesion);
        let mut dx = CtxDispositivo {
            claves: cd,
            pares: pd,
            nombre: "epo2",
            version_navius: "1.0.17",
            ahora: AH,
            ahora_ms: AH * 1000,
            ventana_pin: ven,
            sesion: ses,
        };
        let s = rd.tratar(Mensaje::SondaReloj(SondaReloj { t1: 5 }).into(), &mut dx);
        assert!(s.mensajes.is_empty() && s.sucesos.is_empty() && !s.cerrar);
    }

    /// El diseñador también mide (las dos pantallas tienen que enseñar lo
    /// mismo) y además contesta las sondas del teléfono.
    #[test]
    fn el_disenador_contesta_sondas_y_mide_las_suyas() {
        let mut e = Esc::nuevo();
        e.pz.dar_alta("epo2", &e.cd.huella(), &e.cd.clave_pub_b64(), AH);
        let canon = canon_autenticacion(&e.cd.huella(), &e.cz.huella(), "AAEC");
        let (cz, pz) = (&e.cz, &mut e.pz);
        let mut zx = CtxDisenador {
            claves: cz,
            pares: pz,
            nombre: "despacho",
            version: "0.1",
            ahora: AH,
            ahora_ms: AH * 1000,
        };
        let mut rz = RolDisenador::nuevo();
        let ch = AuthChallenge {
            nonce: "AAEC".into(),
            reanudar_sesion: None,
            huella_dispositivo: e.cd.huella(),
            firma_dispositivo: e.cd.firmar(&canon),
        };
        let sal = rz.tratar(Mensaje::AuthChallenge(ch).into(), &mut zx);
        assert!(matches!(&sal.sucesos[..], [Suceso::SesionAbierta { .. }]));
        let mut pendiente = Some(sonda_de(&sal.mensajes));

        // Una sonda del teléfono se contesta en el acto (t2 = t3 = el reloj de
        // este extremo: aquí no hay nada que cocinar).
        let sal = rz.tratar(Mensaje::SondaReloj(SondaReloj { t1: 777 }).into(), &mut zx);
        match &sal.mensajes[..] {
            [Mensaje::RespuestaReloj(r)] => {
                assert_eq!(r.t1, 777);
                assert_eq!(r.t2, AH * 1000);
                assert_eq!(r.t3, r.t2);
            }
            otro => panic!("se esperaba una clock_reply, llegó {otro:?}"),
        }

        for rtt in [14i64, 4, 50] {
            let sonda = pendiente.expect("toca sonda");
            zx.ahora_ms += rtt;
            let t2 = sonda.t1 - 40 + rtt / 2; // este reloj va 40 ms por detrás
            let t3 = t2 + 1;
            let sal = rz.tratar(
                Mensaje::RespuestaReloj(RespuestaReloj { t1: sonda.t1, t2, t3 }).into(),
                &mut zx,
            );
            assert!(sal.sucesos.iter().any(|x| matches!(x, Suceso::RelojMedido { .. })));
            pendiente = sal.mensajes.iter().find_map(|m| match m {
                Mensaje::SondaReloj(s) => Some(s.clone()),
                _ => None,
            });
        }
        assert!(pendiente.is_none());
        assert_eq!(rz.reloj().muestras(), SONDAS);
        assert_eq!(rz.reloj().rtt_ms(), 3);
        assert!((rz.reloj().desfase_ms() + 40).abs() <= 1, "{}", rz.reloj().desfase_ms());
    }

    // ─── Spec 2.4: enlace perdido con plazo y acciones (contrato §5) ─────────

    /// El enlace cae: se reintenta solo hasta 30 s; al vencer, el diseñador
    /// queda en `enlace_perdido` (dos acciones explícitas) y nada se reintenta
    /// por su cuenta.
    #[test]
    fn el_enlace_perdido_tiene_plazo_y_acciones() {
        let mut e = Esc::nuevo();
        e.pz.dar_alta("epo2", &e.cd.huella(), &e.cd.clave_pub_b64(), AH);
        let canon = canon_autenticacion(&e.cd.huella(), &e.cz.huella(), "AAEC");
        let mut rz = RolDisenador::nuevo();
        let ch = AuthChallenge {
            nonce: "AAEC".into(),
            reanudar_sesion: None,
            huella_dispositivo: e.cd.huella(),
            firma_dispositivo: e.cd.firmar(&canon),
        };
        let id = {
            let (cz, pz) = (&e.cz, &mut e.pz);
            let mut zx = CtxDisenador {
                claves: cz,
                pares: pz,
                nombre: "despacho",
                version: "0.1",
                ahora: AH,
                ahora_ms: AH * 1000,
            };
            let sal = rz.tratar(Mensaje::AuthChallenge(ch).into(), &mut zx);
            match &sal.sucesos[..] {
                [Suceso::SesionAbierta { sesion_id, .. }] => sesion_id.clone(),
                otros => panic!("{otros:?}"),
            }
        };
        assert_eq!(*rz.enlace(), Enlace::Vivo { sesion_id: id.clone() });

        // Se cae el socket: ventana de 30 s, con el mismo id de sesión.
        let sal = rz.conexion_caida(AH);
        match &sal.sucesos[..] {
            [Suceso::EnlaceReintentando { sesion_id, segundos }] => {
                assert_eq!(sesion_id, &id);
                assert_eq!(*segundos, ESPERA_RECONEXION_S);
            }
            otros => panic!("{otros:?}"),
        }
        assert_eq!(rz.enlace().segundos_restantes(AH + 10), 20);

        // Otro intento fallido NO renueva el plazo: son 30 s desde la caída.
        rz.conexion_caida(AH + 12);
        assert_eq!(rz.enlace().segundos_restantes(AH + 12), 18);

        // Antes del plazo no pasa nada; al vencer, `enlace_perdido`.
        assert!(rz.revisar_enlace(AH + 29).sucesos.is_empty());
        let sal = rz.revisar_enlace(AH + 30);
        assert!(matches!(&sal.sucesos[..], [Suceso::EnlacePerdido { sesion_id }] if *sesion_id == id));
        assert!(rz.enlace().perdido());
        // Y una caída más ya no reabre nada: hacen falta las acciones.
        let sal = rz.conexion_caida(AH + 31);
        assert!(matches!(&sal.sucesos[..], [Suceso::EnlacePerdido { .. }]));
        assert!(rz.enlace().perdido());

        // Acción explícita «reintentar»: ventana nueva de 30 s.
        let sal = rz.reintentar(AH + 40);
        assert!(matches!(
            &sal.sucesos[..],
            [Suceso::EnlaceReintentando { segundos, .. }] if *segundos == ESPERA_RECONEXION_S
        ));
        assert_eq!(rz.enlace().segundos_restantes(AH + 40), ESPERA_RECONEXION_S);

        // Acción explícita «abortar»: se deja de esperar.
        let sal = rz.abortar();
        assert!(matches!(&sal.sucesos[..], [Suceso::Aviso { .. }]));
        assert_eq!(*rz.enlace(), Enlace::Inactivo);
        assert!(rz.sesion().is_none());
        assert!(rz.revisar_enlace(AH + 100).sucesos.is_empty(), "abortado es abortado");
    }

    /// El relleno del banco de carga no es un mensaje de la sesión: se ignora,
    /// no produce salida y no cierra nada (cientos por segundo).
    #[test]
    fn el_relleno_del_banco_no_rompe_la_conversacion() {
        let mut e = Esc::nuevo();
        let (mut rd, _rz, _id) = sesion_abierta(&mut e);
        let (cd, pd) = (&e.cd, &mut e.pd);
        let (ven, ses) = (&mut e.ventana, &mut e.sesion);
        let mut dx = CtxDispositivo {
            claves: cd,
            pares: pd,
            nombre: "epo2",
            version_navius: "1.0.17",
            ahora: AH,
            ahora_ms: AH * 1000,
            ventana_pin: ven,
            sesion: ses,
        };
        let relleno = Mensaje::Relleno(super::super::mensajes::Relleno {
            n: 1,
            ts_ms: AH * 1000,
            relleno: "x".repeat(64),
        });
        let sal = rd.tratar(Entrada { mensaje: relleno, canal: super::super::quadro::Canal::Mirror, secuencia: 9 }, &mut dx);
        assert!(sal.mensajes.is_empty() && sal.sucesos.is_empty() && !sal.cerrar);
    }

    /// Si la reserva vence MIENTRAS el reto viaja, el teléfono cumple lo que
    /// prometió en el reto: el id que el diseñador ya se apuntó. Los dos
    /// extremos tienen que hablar del mismo `sesion_id`, o la primera orden con
    /// id (2.5/2.6) se la comería un «esa sesión no es la mía».
    #[test]
    fn la_reserva_que_vence_durante_el_reto_no_cambia_el_id() {
        let mut e = Esc::nuevo();
        let (mut rd, _rz, id) = sesion_abierta(&mut e);
        {
            let (cd, pd) = (&e.cd, &mut e.pd);
            let (ven, ses) = (&mut e.ventana, &mut e.sesion);
            let mut dx = CtxDispositivo {
                claves: cd,
                pares: pd,
                nombre: "epo2",
                version_navius: "1.0.17",
                ahora: AH,
                ahora_ms: AH * 1000,
                ventana_pin: ven,
                sesion: ses,
            };
            rd.conexion_cerrada(&mut dx);
        }
        // El diseñador vuelve a los 5 s: el reto le promete la sesión de antes.
        let mut rd2 = RolDispositivo::nuevo();
        let (cd, pd) = (&e.cd, &mut e.pd);
        let (ven, ses) = (&mut e.ventana, &mut e.sesion);
        let mut dx = CtxDispositivo {
            claves: cd,
            pares: pd,
            nombre: "epo2",
            version_navius: "1.0.17",
            ahora: AH + 5,
            ahora_ms: (AH + 5) * 1000,
            ventana_pin: ven,
            sesion: ses,
        };
        let (cz, pz) = (&e.cz, &mut e.pz);
        let mut rz = RolDisenador::nuevo();
        let mut zx = CtxDisenador {
            claves: cz,
            pares: pz,
            nombre: "despacho",
            version: "0.1",
            ahora: AH + 5,
            ahora_ms: (AH + 5) * 1000,
        };
        let s = rd2.tratar(Mensaje::Hello(rz.hello(&zx)).into(), &mut dx);
        let ch = desafio(&s.mensajes);
        assert_eq!(ch.reanudar_sesion.as_deref(), Some(id.as_str()));
        let _ = rz.tratar(Mensaje::AuthChallenge(ch.clone()).into(), &mut zx);
        // ... pero la respuesta llega pasados los 30 s.
        let firma = e.cz.firmar(&canon_autenticacion(&e.cd.huella(), &e.cz.huella(), &ch.nonce));
        dx.ahora = AH + ESPERA_RECONEXION_S + 10;
        let s = rd2.tratar(
            Mensaje::AuthResponde(AuthResponde { huella: e.cz.huella(), firma }).into(),
            &mut dx,
        );
        assert!(
            s.sucesos.iter().any(|x| matches!(x, Suceso::EsperaVencida { .. })),
            "la reserva venció por el camino: {:?}",
            s.sucesos
        );
        match s
            .sucesos
            .iter()
            .find(|x| matches!(x, Suceso::SesionReanudada { .. }))
        {
            Some(Suceso::SesionReanudada { sesion_id, .. }) => {
                assert_eq!(sesion_id, &id, "se cumple lo prometido en el reto")
            }
            otro => panic!("se esperaba SesionReanudada, llegó {otro:?}"),
        }
        assert_eq!(dx.sesion.as_ref().map(|s| s.sesion_id.clone()), Some(id));
    }

    /// El teléfono perdió la sesión (revocación, reinicio) y el diseñador
    /// vuelve: el cable se recupera y hay sesión, pero **no** la de antes. No se
    /// miente con `enlace_perdido` —el enlace está vivo—, pero decirlo expreso
    /// es lo único que impide leer la tanda nueva como si fuera la perdida.
    #[test]
    fn volver_sin_que_el_telefono_recuerde_la_sesion_se_avis() {
        let mut e = Esc::nuevo();
        let (_rd, mut rz, id) = sesion_abierta(&mut e);
        // El diseñador sufre la caída: se abre su ventana de §5.
        let _ = rz.conexion_caida(AH + 2);
        // Y el teléfono, mientras, se quedó sin sesión.
        e.sesion = None;
        let mut rd2 = RolDispositivo::nuevo();
        let (cd, pd) = (&e.cd, &mut e.pd);
        let (ven, ses) = (&mut e.ventana, &mut e.sesion);
        let mut dx = CtxDispositivo {
            claves: cd,
            pares: pd,
            nombre: "epo2",
            version_navius: "1.0.17",
            ahora: AH + 5,
            ahora_ms: (AH + 5) * 1000,
            ventana_pin: ven,
            sesion: ses,
        };
        let (cz, pz) = (&e.cz, &mut e.pz);
        let mut zx = CtxDisenador {
            claves: cz,
            pares: pz,
            nombre: "despacho",
            version: "0.1",
            ahora: AH + 5,
            ahora_ms: (AH + 5) * 1000,
        };
        let s = rd2.tratar(Mensaje::Hello(rz.hello(&zx)).into(), &mut dx);
        let ch = desafio(&s.mensajes);
        assert!(ch.reanudar_sesion.is_none(), "no hay nada que reanudar");
        let sa = rz.tratar(Mensaje::AuthChallenge(ch).into(), &mut zx);
        let avisos: Vec<&str> = sa
            .sucesos
            .iter()
            .filter_map(|x| match x {
                Suceso::Aviso { texto } => Some(texto.as_str()),
                _ => None,
            })
            .collect();
        assert!(
            avisos.iter().any(|t| t.contains("no guardó la sesión")),
            "hay que decir que la sesión anterior se perdió: {avisos:?}"
        );
        assert!(sa
            .sucesos
            .iter()
            .any(|x| matches!(x, Suceso::SesionAbierta { .. })));
        assert_ne!(
            rz.enlace().sesion_id().unwrap_or_default(),
            id.as_str(),
            "y el id es el de la sesión nueva, no el viejo"
        );
    }

    // ── La cadencia del reintento (spec 2.4, §5) ──────────────────────

    /// Sin espera abierta no se toca el socket: un enlace vivo o inactivo no
    /// necesita que nadie lo reinicie cada dos segundos.
    #[test]
    fn sin_espera_abierta_nadie_toca_el_socket() {
        for hay_socket in [false, true] {
            let orden = orden_del_socket(false, 1_000, 0, hay_socket, 990);
            assert_eq!(orden, OrdenSocket::Nada, "sin Reintentando no hay orden");
        }
    }

    /// Un intento en marcha no se pisa. Es el fallo que hacía imposible la AC:
    /// abrir socket cada latido abortaba el anterior, su `disconnected` se
    /// aplicaba al nuevo y el `hello` no salía nunca.
    #[test]
    fn un_intento_en_marcha_no_se_pisa() {
        let orden = orden_del_socket(true, 1_000, 990, true, 999);
        assert_eq!(orden, OrdenSocket::Esperar, "el socket de hace 1 s tiene turno");
    }

    /// Pero un intento colgado tampoco puede ser una espera indefinida: a la
    /// cadencia x2 se corta y el siguiente latido abre otro.
    #[test]
    fn un_intento_colgado_se_corta() {
        let orden = orden_del_socket(true, 1_000, 990, true, 1_000 - 2 * CADENCIA_REINTENTO_S);
        assert_eq!(orden, OrdenSocket::Cortar);
    }

    /// Sin socket y con el momento llegado, la orden es abrir. Antes del
    /// momento, no: la cadencia también es parte de la AC (no martillar al
    /// teléfono cada 10 ms).
    #[test]
    fn sin_socket_se_abre_cuando_toca_y_no_antes() {
        assert_eq!(orden_del_socket(true, 1_000, 1_000, false, 0), OrdenSocket::Abrir);
        assert_eq!(orden_del_socket(true, 1_000, 1_002, false, 0), OrdenSocket::Nada);
    }

    /// 3.2: un `file_trozo` por su canal no puede cortar. Antes del registro el
    /// codec lo tomaba por «tipo desconocido» (`protocolo` + cierre) y, si
    /// llegaba a la máquina, el `otro => cerrar` de las dos fases hacía lo
    /// mismo. Ahora el armazón lo resuelve antes, y esta prueba fija las dos
    /// mitades: el codec lo entrega y la máquina no lo toma por inesperado.
    #[test]
    fn un_file_trozo_por_su_canal_no_corta_el_emparejamiento() {
        use crate::enlace::canal::mensajes::SessionStart;
        use crate::enlace::canal::quadro::{descuadrar, encuadrar};
        use crate::enlace::canal::{Absorcion, Canal, TipoCtl};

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
            ahora_ms: AH * 1000,
            ventana_pin: &mut e.ventana,
            sesion: &mut e.sesion,
        };
        let mut zx = CtxDisenador {
            claves: &e.cz,
            pares: &mut e.pz,
            nombre: "despacho",
            version: "0.1",
            ahora: AH,
            ahora_ms: AH * 1000,
        };
        // Abrir la sesión de verdad (PIN + reto + firma): el caso que importa
        // es «con el emparejamiento vivo».
        rd.tratar(Mensaje::Hello(rz.hello(&zx)).into(), &mut dx);
        let s = rd.tratar(Mensaje::PairBegin(rz.pair_begin(&zx, PIN)).into(), &mut dx);
        let r = respuesta(&paso_disenador(&mut rz, &mut zx, &s.mensajes));
        let s = rd.tratar(Mensaje::AuthResponde(r).into(), &mut dx);
        assert!(matches!(&s.sucesos[..], [Suceso::SesionAbierta { .. }]), "{:?}", s.sucesos);

        // El cuadro viaja por `file` y el codec lo reconoce (antes era
        // `ErrorCuadro::Protocolo` por tipo fuera del registro).
        let mut bytes = encuadrar(
            TipoCtl::FileTrozo,
            Canal::File,
            1,
            br#"{"nombre":"traza.gpx","offset":0,"datos":"AAE="}"#,
        );
        let cuadro = match descuadrar(&mut bytes) {
            Absorcion::Cuadro(c) => *c,
            otro => panic!("el codec debía entregar el trozo, llegó {otro:?}"),
        };
        let entrada = Mensaje::analizar_cuadro(&cuadro).expect("trozo por su canal");
        let sal = rd.tratar(entrada, &mut dx);
        assert!(!sal.cerrar, "un file_trozo no cierra la conexión");
        assert!(
            !sal.sucesos.iter().any(|x| matches!(x, Suceso::Rechazo { .. })),
            "no se rechaza como inesperado: {:?}",
            sal.sucesos
        );
        assert!(sal.mensajes.is_empty());

        // Y la misma verdad en el otro rol: un `file_ready` no le corta la
        // sesión al diseñador.
        let sal = rz.tratar(
            Mensaje::FileReady(crate::enlace::canal::mensajes::FileReady::aceptando("traza.gpx", 0))
                .into(),
            &mut zx,
        );
        assert!(!sal.cerrar);
        assert!(!sal.sucesos.iter().any(|x| matches!(x, Suceso::Rechazo { .. })));

        // El arranque local también lo resuelve el armazón: la máquina no lo
        // toma por «inesperado».
        let sal = rd.tratar(
            Mensaje::SessionStart(SessionStart {
                sesion_id: "s".into(),
                modo: SessionStart::MODO_LOCAL.into(),
                fichero: "traza.gpx".into(),
                fichero_hash: "a".repeat(64),
                semilla: None,
                cadencia_hz: None,
                hora_inicio_utc: None,
                modelo_resumen: None,
            })
            .into(),
            &mut dx,
        );
        assert!(!sal.cerrar);
    }

    /// 4.3: un lote de Telemetría o una instantánea NO cierran la sesión ni
    /// se rechazan como «inesperado»: los manda el teléfono y los consume el
    /// armazón. Pasado real en la verificación: el primer `tel_lote` mataba la
    /// sesión del arnés y sólo llegaba uno.
    #[test]
    fn el_lote_de_telemetria_no_corta_la_sesion() {
        let mut e = Esc::nuevo();
        let mut rz = RolDisenador::nuevo();
        let mut zx = CtxDisenador {
            claves: &e.cz,
            pares: &mut e.pz,
            nombre: "despacho",
            version: "0.1",
            ahora: AH,
            ahora_ms: AH * 1000,
        };
        use crate::enlace::canal::mensajes::{Snapshot, TelLote};
        for m in [
            Mensaje::TelLote(TelLote { datos: "{\"ver\":1,\"reg\":[]}".into() }),
            Mensaje::Snapshot(Snapshot { datos: "{}".into() }),
        ] {
            let nombre = format!("{m:?}");
            let sal = rz.tratar(m.into(), &mut zx);
            assert!(!sal.cerrar, "un {nombre} no cierra la sesión");
            assert!(
                !sal.sucesos.iter().any(|x| matches!(x, Suceso::Rechazo { .. })),
                "ni se rechaza como inesperado: {:?}",
                sal.sucesos
            );
        }
    }

    /// 3.2: la dirección del Fichero, en el rol que faltaba. `file_push`,
    /// `file_trozo` y `session_start` viajan **del diseñador al teléfono**;
    /// recibirlos es un emisor confundido, y la máquina del diseñador tiene que
    /// cortar por `protocolo` como con cualquier mensaje que no le toca. Los dos
    /// acuses y la decisión del panel sí son suyos y no cortan.
    #[test]
    fn el_disenador_rechaza_lo_que_solo_viaja_en_el_otro_sentido() {
        use crate::enlace::canal::mensajes::{FilePush, FileReady, PanelDecision, SessionStart};
        use crate::enlace::canal::{DecisionPanel, Motivo};

        let mut e = Esc::nuevo();
        let mut rz = RolDisenador::nuevo();
        let mut zx = CtxDisenador {
            claves: &e.cz,
            pares: &mut e.pz,
            nombre: "despacho",
            version: "0.1",
            ahora: AH,
            ahora_ms: AH * 1000,
        };
        let del_otro_sentido = [
            Mensaje::FilePush(FilePush {
                nombre: "traza.gpx".into(),
                tam: 10,
                sha256: "a".repeat(64),
                version_fichero: "1.0".into(),
            }),
            Mensaje::FileTrozo(crate::enlace::canal::mensajes::FileTrozo::nuevo(
                "traza.gpx",
                0,
                b"x",
            )),
            Mensaje::SessionStart(SessionStart {
                sesion_id: "s".into(),
                modo: SessionStart::MODO_LOCAL.into(),
                fichero: "traza.gpx".into(),
                fichero_hash: "a".repeat(64),
                semilla: None,
                cadencia_hz: None,
                hora_inicio_utc: None,
                modelo_resumen: None,
            }),
        ];
        for m in del_otro_sentido {
            let sal = rz.tratar(m.clone().into(), &mut zx);
            assert!(sal.cerrar, "{m:?} debía cortar: se manda, no se recibe");
            assert!(
                sal.sucesos
                    .iter()
                    .any(|s| matches!(s, Suceso::Rechazo { motivo: Motivo::Protocolo, .. })),
                "{m:?}: el motivo es protocolo, {:?}",
                sal.sucesos
            );
        }
        // Los del sentido bueno: el diseñador los recibe y no cortan nada.
        for m in [
            Mensaje::FileReady(FileReady::aceptando("traza.gpx", 0)),
            Mensaje::PanelDecision(PanelDecision {
                nombre: "traza.gpx".into(),
                decision: DecisionPanel::CerrarSinDecidir,
            }),
        ] {
            let sal = rz.tratar(m.clone().into(), &mut zx);
            assert!(!sal.cerrar, "{m:?} es del teléfono: no puede cortar");
            assert!(!sal.sucesos.iter().any(|s| matches!(s, Suceso::Rechazo { .. })), "{m:?}");
        }
    }
}
