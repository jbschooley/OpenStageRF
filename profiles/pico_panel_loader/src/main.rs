// SPDX-License-Identifier: AGPL-3.0-or-later
#![no_std]
#![no_main]
use embassy_time::{with_timeout, Duration};
use osrf_board_pico_panel::{self as board, BusCommand};
use osrf_panel::update::{self, Receiver};
#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    loop {
        cortex_m::asm::wfi();
    }
}
#[embassy_executor::main]
async fn main(_spawner: embassy_executor::Spawner) {
    let (mut bus, mut flash, mut watchdog, button) = board::loader_resources();
    // Let the recovery key's pull-up settle before sampling it.
    embassy_time::Timer::after_millis(2).await;
    let button = button.is_low();
    let requested = watchdog.get_scratch(0) == update::SCRATCH;
    watchdog.set_scratch(0, 0);
    // Recovery is deterministic on every reset; pending record is erased last.
    let active = update::recover(&mut flash, board::BOARD);
    if matches!(active, Ok(Some(_))) && !requested && !button {
        unsafe {
            board::boot_app();
        }
    }
    let mut receiver = Receiver::new(board::BOARD);
    let mut packet = [0; 32];
    let mut info = true;
    loop {
        match bus.listen(&mut packet).await {
            Ok(command) => {
                if let BusCommand::Write(n) | BusCommand::WriteRead(n) = command {
                    info = packet[..n] == [update::INFO];
                    if !info && matches!(command, BusCommand::Write(_)) {
                        let _ = receiver.write(&mut flash, &packet[..n]);
                    }
                }
                if matches!(command, BusCommand::Read | BusCommand::WriteRead(_)) {
                    let reply = if info {
                        receiver.info(&mut flash)
                    } else {
                        [0; 32]
                    };
                    if !matches!(
                        with_timeout(Duration::from_millis(50), board::respond(&mut bus, &reply))
                            .await,
                        Ok(Ok(_))
                    ) {
                        bus.reset();
                    }
                }
                if receiver.run {
                    watchdog.set_scratch(0, 0);
                    board::reboot(&mut watchdog);
                }
            }
            Err(_) => bus.reset(),
        }
    }
}
