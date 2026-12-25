use crate::model::AppSettings;
use serialport::{ClearBuffer, DataBits, FlowControl, Parity, SerialPort, StopBits};
use std::io::Write;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

struct ActiveConnection {
    port_name: String,
    baud_rate: u32,
    parity: String,
    flow_control: String,
    port: Box<dyn SerialPort>,
}

#[derive(Clone)]
pub struct PlotterController {
    pub is_sending: Arc<AtomicBool>,
    pub is_paused: Arc<AtomicBool>,
    pub is_aborted: Arc<AtomicBool>,
    pub progress: Arc<Mutex<f32>>,
    pub status: Arc<Mutex<String>>,
    conn: Arc<Mutex<Option<ActiveConnection>>>,
}

impl PlotterController {
    pub fn new() -> Self {
        Self {
            is_sending: Arc::new(AtomicBool::new(false)),
            is_paused: Arc::new(AtomicBool::new(false)),
            is_aborted: Arc::new(AtomicBool::new(false)),
            progress: Arc::new(Mutex::new(0.0)),
            status: Arc::new(Mutex::new("Ожидание отправки (0%)".to_string())),
            conn: Arc::new(Mutex::new(None)),
        }
    }

    pub fn available_ports() -> Vec<String> {
        let mut list: Vec<String> = serialport::available_ports()
            .unwrap_or_default()
            .into_iter()
            .map(|p| p.port_name)
            .collect();
        if list.is_empty() {
            list = vec!["COM1".into(), "COM2".into(), "COM3".into(), "COM4".into()];
        }
        list
    }

    pub fn send_hpgl(&self, hpgl: String, settings: AppSettings) {
        if self.is_sending.load(Ordering::Relaxed) {
            return;
        }
        self.is_sending.store(true, Ordering::Relaxed);
        self.is_paused.store(false, Ordering::Relaxed);
        self.is_aborted.store(false, Ordering::Relaxed);
        *self.progress.lock().unwrap() = 0.0;
        *self.status.lock().unwrap() = format!("Подготовка {}...", settings.com_port);

        let ctrl = self.clone();
        thread::spawn(move || {
            let mut guard = ctrl.conn.lock().unwrap();

            // Проверяем, совпадает ли уже открытый порт с текущими настройками
            let need_open = match guard.as_ref() {
                Some(c) => {
                    c.port_name != settings.com_port
                        || c.baud_rate != settings.baud_rate
                        || c.parity != settings.parity
                        || c.flow_control != settings.flow_control
                }
                None => true,
            };

            if need_open {
                // Закрываем старый порт только если пользователь выбрал другой COM-порт или скорость
                *guard = None;
                thread::sleep(Duration::from_millis(50));

                let data_bits = if settings.data_bits == 7 { DataBits::Seven } else { DataBits::Eight };
                let stop_bits = if settings.stop_bits == 2 { StopBits::Two } else { StopBits::One };
                let parity = match settings.parity.as_str() {
                    "Odd" => Parity::Odd,
                    "Even" => Parity::Even,
                    _ => Parity::None,
                };
                let flow = if settings.flow_control == "RTS/CTS" {
                    FlowControl::Hardware
                } else {
                    FlowControl::None
                };

                match serialport::new(&settings.com_port, settings.baud_rate)
                    .data_bits(data_bits)
                    .stop_bits(stop_bits)
                    .parity(parity)
                    .flow_control(flow)
                    .timeout(Duration::from_millis(1000))
                    .open()
                {
                    Ok(mut p) => {
                        let _ = p.write_data_terminal_ready(true);
                        let _ = p.write_request_to_send(true);
                        let _ = p.clear(ClearBuffer::All);
                        thread::sleep(Duration::from_millis(30));
                        *guard = Some(ActiveConnection {
                            port_name: settings.com_port.clone(),
                            baud_rate: settings.baud_rate,
                            parity: settings.parity.clone(),
                            flow_control: settings.flow_control.clone(),
                            port: p,
                        });
                    }
                    Err(e) => {
                        *ctrl.status.lock().unwrap() = format!("Ошибка открытия {}: {}", settings.com_port, e);
                        ctrl.is_sending.store(false, Ordering::Relaxed);
                        return;
                    }
                }
            }

            let active = guard.as_mut().unwrap();
            let _ = active.port.write_data_terminal_ready(true);
            let _ = active.port.write_request_to_send(true);
            let _ = active.port.clear(ClearBuffer::Output);

            let cmds: Vec<&str> = hpgl.split(';').filter(|s| !s.is_empty()).collect();
            let total = cmds.len().max(1);

            for (idx, cmd) in cmds.iter().enumerate() {
                if ctrl.is_aborted.load(Ordering::Relaxed) {
                    let _ = active.port.write_all(b"PU;IN;");
                    let _ = active.port.flush();
                    *ctrl.status.lock().unwrap() = "Остановлено!".to_string();
                    ctrl.is_sending.store(false, Ordering::Relaxed);
                    return;
                }
                while ctrl.is_paused.load(Ordering::Relaxed) && !ctrl.is_aborted.load(Ordering::Relaxed) {
                    thread::sleep(Duration::from_millis(50));
                }

                let chunk = format!("{};", cmd);
                if let Err(e) = active.port.write_all(chunk.as_bytes()) {
                    // При сбое записи сбрасываем кэшированный дескриптор, чтобы следующий запуск переоткрыл порт
                    *guard = None;
                    *ctrl.status.lock().unwrap() = format!("Ошибка записи: {}", e);
                    ctrl.is_sending.store(false, Ordering::Relaxed);
                    return;
                }

                if idx % 16 == 15 {
                    let _ = active.port.flush();
                    thread::sleep(Duration::from_millis(2));
                }

                let pct = ((idx + 1) as f32) / (total as f32);
                *ctrl.progress.lock().unwrap() = pct;
                *ctrl.status.lock().unwrap() = format!("Отправка: {:.0}% ({}/{})", pct * 100.0, idx + 1, total);
            }

            let _ = active.port.flush();
            // НЕ закрываем порт (не вызываем drop), чтобы USB-COM адаптер оставался активным!
            *ctrl.progress.lock().unwrap() = 1.0;
            *ctrl.status.lock().unwrap() = format!("Резка завершена ({} активен)", settings.com_port);
            ctrl.is_sending.store(false, Ordering::Relaxed);
        });
    }
}
