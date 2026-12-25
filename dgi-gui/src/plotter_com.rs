use crate::model::AppSettings;
use serialport::{ClearBuffer, DataBits, FlowControl, Parity, SerialPort, StopBits};
use std::io::Write;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

#[derive(Clone)]
pub struct PlotterController {
    pub is_sending: Arc<AtomicBool>,
    pub is_paused: Arc<AtomicBool>,
    pub is_aborted: Arc<AtomicBool>,
    pub progress: Arc<Mutex<f32>>,
    pub status: Arc<Mutex<String>>,
}

impl PlotterController {
    pub fn new() -> Self {
        Self {
            is_sending: Arc::new(AtomicBool::new(false)),
            is_paused: Arc::new(AtomicBool::new(false)),
            is_aborted: Arc::new(AtomicBool::new(false)),
            progress: Arc::new(Mutex::new(0.0)),
            status: Arc::new(Mutex::new("Ожидание отправки (0%)".to_string())),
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
        *self.status.lock().unwrap() = format!("Сброс и открытие {}...", settings.com_port);

        let ctrl = self.clone();
        thread::spawn(move || {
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

            let port_res = serialport::new(&settings.com_port, settings.baud_rate)
                .data_bits(data_bits)
                .stop_bits(stop_bits)
                .parity(parity)
                .flow_control(flow)
                .timeout(Duration::from_millis(500))
                .open();

            let mut port = match port_res {
                Ok(p) => p,
                Err(e) => {
                    *ctrl.status.lock().unwrap() = format!("Ошибка порта {}: {}", settings.com_port, e);
                    ctrl.is_sending.store(false, Ordering::Relaxed);
                    return;
                }
            };

            // Принудительная переинициализация COM-порта и линий DTR/RTS перед каждой резкой
            reinit_serial_port(&mut port);

            let cmds: Vec<&str> = hpgl.split(';').filter(|s| !s.is_empty()).collect();
            let total = cmds.len().max(1);

            for (idx, cmd) in cmds.iter().enumerate() {
                if ctrl.is_aborted.load(Ordering::Relaxed) {
                    let _ = port.write_all(b"PU;IN;");
                    let _ = port.flush();
                    close_serial_port(port);
                    *ctrl.status.lock().unwrap() = "Остановлено!".to_string();
                    ctrl.is_sending.store(false, Ordering::Relaxed);
                    return;
                }
                while ctrl.is_paused.load(Ordering::Relaxed) && !ctrl.is_aborted.load(Ordering::Relaxed) {
                    thread::sleep(Duration::from_millis(50));
                }

                let chunk = format!("{};", cmd);
                if let Err(e) = port.write_all(chunk.as_bytes()) {
                    close_serial_port(port);
                    *ctrl.status.lock().unwrap() = format!("Ошибка записи: {}", e);
                    ctrl.is_sending.store(false, Ordering::Relaxed);
                    return;
                }

                // Небольшая пауза каждые 16 команд, чтобы не переполнить внутренний буфер плоттера
                if idx % 16 == 15 {
                    let _ = port.flush();
                    thread::sleep(Duration::from_millis(2));
                }

                let pct = ((idx + 1) as f32) / (total as f32);
                *ctrl.progress.lock().unwrap() = pct;
                *ctrl.status.lock().unwrap() = format!("Отправка: {:.0}% ({}/{})", pct * 100.0, idx + 1, total);
            }

            let _ = port.flush();
            thread::sleep(Duration::from_millis(80));
            close_serial_port(port);

            *ctrl.progress.lock().unwrap() = 1.0;
            *ctrl.status.lock().unwrap() = "Резка завершена (100%)".to_string();
            ctrl.is_sending.store(false, Ordering::Relaxed);
        });
    }
}

fn reinit_serial_port(port: &mut Box<dyn SerialPort>) {
    let _ = port.clear(ClearBuffer::All);
    let _ = port.write_data_terminal_ready(false);
    let _ = port.write_request_to_send(false);
    thread::sleep(Duration::from_millis(40));
    let _ = port.write_data_terminal_ready(true);
    let _ = port.write_request_to_send(true);
    let _ = port.clear(ClearBuffer::All);
    thread::sleep(Duration::from_millis(30));
}

fn close_serial_port(mut port: Box<dyn SerialPort>) {
    let _ = port.clear(ClearBuffer::All);
    let _ = port.write_data_terminal_ready(false);
    let _ = port.write_request_to_send(false);
    thread::sleep(Duration::from_millis(40));
    drop(port);
}
