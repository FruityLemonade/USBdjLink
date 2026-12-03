// SPDX-License-Identifier: GPL-2.0-or-later
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::net::{Ipv4Addr, TcpListener, TcpStream};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::thread;

const OPTION_MAGIC: u64 = 0x4948_4156_454f_5054;
const OPTION_REPLY_MAGIC: u64 = 0x0003_e889_0455_65a9;
const REQUEST_MAGIC: u32 = 0x2560_9513;
const REPLY_MAGIC: u32 = 0x6744_6698;
const FIXED_NEWSTYLE: u16 = 1;
const NO_ZEROES: u16 = 2;
const TRANSMISSION_FLAGS: u16 = 1 | 2; // HAS_FLAGS | READ_ONLY
const OPT_EXPORT_NAME: u32 = 1;
const OPT_ABORT: u32 = 2;
const OPT_INFO: u32 = 6;
const OPT_GO: u32 = 7;
const REP_ACK: u32 = 1;
const REP_INFO: u32 = 3;
const REP_ERR_UNSUP: u32 = 0x8000_0001;
const REP_ERR_INVALID: u32 = 0x8000_0003;
const REP_ERR_UNKNOWN: u32 = 0x8000_0006;
const CMD_READ: u16 = 0;
const CMD_WRITE: u16 = 1;
const CMD_DISC: u16 = 2;
const MAX_READ: u32 = 32 * 1024 * 1024;
const MAX_OPTION: u32 = 64 * 1024;

trait ReadBe: Read {
    fn array<const N: usize>(&mut self) -> io::Result<[u8; N]> {
        let mut bytes = [0; N];
        self.read_exact(&mut bytes)?;
        Ok(bytes)
    }

    fn u16(&mut self) -> io::Result<u16> {
        Ok(u16::from_be_bytes(self.array()?))
    }

    fn u32(&mut self) -> io::Result<u32> {
        Ok(u32::from_be_bytes(self.array()?))
    }

    fn u64(&mut self) -> io::Result<u64> {
        Ok(u64::from_be_bytes(self.array()?))
    }
}

impl<T: Read> ReadBe for T {}

fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

fn option_reply(stream: &mut TcpStream, option: u32, kind: u32, data: &[u8]) -> io::Result<()> {
    let mut reply = Vec::with_capacity(20 + data.len());
    reply.extend(OPTION_REPLY_MAGIC.to_be_bytes());
    reply.extend(option.to_be_bytes());
    reply.extend(kind.to_be_bytes());
    reply.extend((data.len() as u32).to_be_bytes());
    reply.extend(data);
    stream.write_all(&reply)
}

fn check_info(mut data: &[u8]) -> u32 {
    let Ok(name_len) = data.u32() else {
        return REP_ERR_INVALID;
    };
    if data.len() < name_len as usize {
        return REP_ERR_INVALID;
    }
    let (name, mut rest) = data.split_at(name_len as usize);
    let Ok(count) = rest.u16() else {
        return REP_ERR_INVALID;
    };
    if rest.len() != usize::from(count) * 2 {
        return REP_ERR_INVALID;
    }
    if !name.is_empty() {
        return REP_ERR_UNKNOWN;
    }
    REP_INFO
}

fn negotiate(stream: &mut TcpStream, size: u64) -> io::Result<bool> {
    stream.write_all(b"NBDMAGIC")?;
    stream.write_all(&OPTION_MAGIC.to_be_bytes())?;
    stream.write_all(&(FIXED_NEWSTYLE | NO_ZEROES).to_be_bytes())?;
    let flags = stream.u32()?;
    if flags & u32::from(FIXED_NEWSTYLE) == 0 || flags & !u32::from(FIXED_NEWSTYLE | NO_ZEROES) != 0
    {
        return Err(invalid("unsupported NBD client flags"));
    }

    let mut export = [0; 10];
    export[..8].copy_from_slice(&size.to_be_bytes());
    export[8..].copy_from_slice(&TRANSMISSION_FLAGS.to_be_bytes());
    loop {
        if stream.u64()? != OPTION_MAGIC {
            return Err(invalid("invalid NBD option magic"));
        }
        let option = stream.u32()?;
        let len = stream.u32()?;
        if len > MAX_OPTION {
            return Err(invalid("NBD option too large"));
        }
        let mut data = vec![0; len as usize];
        stream.read_exact(&mut data)?;
        match option {
            OPT_EXPORT_NAME => {
                if !data.is_empty() {
                    return Err(invalid("expected the unnamed NBD export"));
                }
                stream.write_all(&export)?;
                if flags & u32::from(NO_ZEROES) == 0 {
                    stream.write_all(&[0; 124])?;
                }
                return Ok(true);
            }
            OPT_ABORT if data.is_empty() => {
                option_reply(stream, option, REP_ACK, &[])?;
                return Ok(false);
            }
            OPT_ABORT => option_reply(stream, option, REP_ERR_INVALID, &[])?,
            OPT_INFO | OPT_GO => {
                let result = check_info(&data);
                if result != REP_INFO {
                    option_reply(stream, option, result, &[])?;
                    continue;
                }
                let mut info = [0; 12]; // NBD_INFO_EXPORT (0)
                info[2..].copy_from_slice(&export);
                option_reply(stream, option, REP_INFO, &info)?;
                option_reply(stream, option, REP_ACK, &[])?;
                if option == OPT_GO {
                    return Ok(true);
                }
            }
            _ => option_reply(stream, option, REP_ERR_UNSUP, &[])?,
        }
    }
}

fn reply(stream: &mut TcpStream, handle: [u8; 8], errno: u32) -> io::Result<()> {
    let mut header = [0; 16];
    header[..4].copy_from_slice(&REPLY_MAGIC.to_be_bytes());
    header[4..8].copy_from_slice(&errno.to_be_bytes());
    header[8..].copy_from_slice(&handle);
    stream.write_all(&header)
}

fn transmit(stream: &mut TcpStream, image: &Mutex<File>, size: u64) -> io::Result<()> {
    let mut buffer = Vec::new();
    let (mut reads, mut bytes_read) = (0u64, 0u64);
    loop {
        if stream.u32()? != REQUEST_MAGIC {
            return Err(invalid("invalid NBD request magic"));
        }
        let flags = stream.u16()?;
        let command = stream.u16()?;
        let handle = stream.array()?;
        let offset = stream.u64()?;
        let len = stream.u32()?;
        match command {
            CMD_DISC => break,
            CMD_WRITE => {
                if len > MAX_READ {
                    return Err(invalid("NBD write too large"));
                }
                if io::copy(&mut stream.take(u64::from(len)), &mut io::sink())? != u64::from(len) {
                    return Err(invalid("truncated NBD write"));
                }
                reply(stream, handle, 1)?; // NBD_EPERM
            }
            CMD_READ
                if flags == 0
                    && len <= MAX_READ
                    && offset <= size
                    && u64::from(len) <= size - offset =>
            {
                buffer.resize(len as usize, 0);
                let result = {
                    let mut image = image.lock().map_err(|_| io::Error::other("image lock"))?;
                    image
                        .seek(SeekFrom::Start(offset))
                        .and_then(|_| image.read_exact(&mut buffer))
                };
                if result.is_err() {
                    reply(stream, handle, 5)?; // NBD_EIO
                    continue;
                }
                reply(stream, handle, 0)?;
                stream.write_all(&buffer)?;
                reads += 1;
                bytes_read += u64::from(len);
            }
            _ => reply(stream, handle, 22)?, // NBD_EINVAL
        }
    }
    eprintln!("Export disconnected after {reads} reads and {bytes_read} bytes");
    Ok(())
}

pub fn serve(path: &Path, port: u16) -> io::Result<()> {
    let image = File::open(path)?;
    let metadata = image.metadata()?;
    let size = metadata.len();
    if !metadata.is_file() || size == 0 || size % 512 != 0 {
        return Err(invalid(
            "expected a nonempty raw image aligned to 512 bytes",
        ));
    }
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, port))?;
    println!("nbd://{}/ ({size} bytes)", listener.local_addr()?);
    let image = Arc::new(Mutex::new(image));
    for connection in listener.incoming() {
        let mut stream = connection?;
        stream.set_nodelay(true)?;
        let image = Arc::clone(&image);
        thread::spawn(move || {
            let result = negotiate(&mut stream, size).and_then(|connected| {
                if connected {
                    transmit(&mut stream, &image, size)?;
                }
                Ok(())
            });
            if let Err(error) = result {
                eprintln!("NBD connection ended: {error}");
            }
        });
    }
    Ok(())
}
