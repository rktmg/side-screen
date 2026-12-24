//! Protocol integration tests — no hardware required.
use sidescreen_protocol::*;

#[test]
fn write_then_read_control_frame() {
    let mut b = Vec::new();
    write_frame(&mut b, MessageKind::Ping, b"hello").unwrap();
    let (k, p) = read_frame(&mut b.as_slice()).unwrap();
    assert_eq!(k, MessageKind::Ping);
    assert_eq!(p, b"hello");
}

#[test]
fn rejects_bad_magic() {
    assert!(matches!(
        read_frame(&mut b"NOPE\x00\x01\x06\x00\x00\x00\x00".as_slice()),
        Err(ProtocolError::BadMagic)
    ));
}

#[test]
fn rejects_oversized_control() {
    let mut b = Vec::new();
    b.extend_from_slice(b"SSRN");
    b.extend_from_slice(&PROTOCOL_VERSION.to_be_bytes());
    b.push(MessageKind::Hello as u8);
    b.extend_from_slice(&(MAX_CONTROL_FRAME as u32 + 1).to_be_bytes());
    assert!(matches!(read_frame(&mut b.as_slice()), Err(ProtocolError::FrameTooLarge(_))));
}

#[test]
fn rejects_unknown_kind() {
    let mut b = Vec::new();
    b.extend_from_slice(b"SSRN");
    b.extend_from_slice(&PROTOCOL_VERSION.to_be_bytes());
    b.push(99u8);
    b.extend_from_slice(&0u32.to_be_bytes());
    assert!(matches!(read_frame(&mut b.as_slice()), Err(ProtocolError::UnknownKind(99))));
}

#[test]
fn video_header_encode_decode() {
    let h = VideoFrameHeader {
        timestamp_micros: 123_456_789, sequence: 42,
        keyframe: true, width: 1920, height: 1080, codec: 1,
    };
    assert_eq!(VideoFrameHeader::decode(&h.encode()).unwrap(), h);
}

#[test]
fn video_header_keyframe_false() {
    let h = VideoFrameHeader {
        timestamp_micros: 1, sequence: 2, keyframe: false, width: 1280, height: 720, codec: 2,
    };
    let d = VideoFrameHeader::decode(&h.encode()).unwrap();
    assert!(!d.keyframe);
    assert_eq!(d.codec, 2);
}

#[test]
fn build_video_payload_roundtrip() {
    let h   = VideoFrameHeader { timestamp_micros:1, sequence:1, keyframe:true, width:1280, height:720, codec:1 };
    let nal = vec![0xABu8; 256];
    let p   = build_video_payload(&h, &nal).unwrap();
    assert_eq!(p.len(), VideoFrameHeader::WIRE_LEN + 256);
    assert_eq!(VideoFrameHeader::decode(&p).unwrap(), h);
    assert_eq!(&p[VideoFrameHeader::WIRE_LEN..], nal.as_slice());
}

#[test]
fn build_video_payload_rejects_empty() {
    let h = VideoFrameHeader { timestamp_micros:0, sequence:0, keyframe:true, width:1920, height:1080, codec:1 };
    assert!(matches!(build_video_payload(&h, &[]), Err(ProtocolError::EmptyPayload)));
}

#[test]
fn split_video_payload_reassembles() {
    let h   = VideoFrameHeader { timestamp_micros:5, sequence:7, keyframe:true, width:1920, height:1080, codec:2 };
    let nal = vec![0x55u8; MAX_VIDEO_CHUNK + 100];
    let chunks = split_video_payload(&h, &nal).unwrap();
    assert!(chunks.len() >= 2);
    assert!(VideoFrameHeader::decode(&chunks[0]).unwrap().keyframe);
    assert!(!VideoFrameHeader::decode(&chunks[1]).unwrap().keyframe);
    const DATA: usize = VideoFrameHeader::WIRE_LEN + VideoChunkHeader::WIRE_LEN;
    let re: Vec<u8> = chunks.iter()
        .flat_map(|c| c[DATA..].iter().copied())
        .collect();
    assert_eq!(re, nal);
}

#[test]
fn stream_receiver_full_lifecycle() {
    let mut rx  = VideoStreamReceiver::new();
    let hdr = VideoFrameHeader { timestamp_micros:0, sequence:1, keyframe:false, width:1920, height:1080, codec:1 };
    assert!(matches!(rx.on_frame(&hdr), Err(StreamError::ConfigNotReceived)));
    rx.on_config(VideoConfig { width:1920, height:1080, fps:60, codec:"h264".into(), bitrate_bps:10_000_000 });
    assert_eq!(rx.state, StreamState::AwaitingKeyframe);
    assert!(!rx.on_frame(&hdr).unwrap());
    assert_eq!(rx.frames_dropped, 1);
    let kf = VideoFrameHeader { keyframe:true, sequence:2, ..hdr };
    assert!(rx.on_frame(&kf).unwrap());
    assert_eq!(rx.state, StreamState::Running);
    assert_eq!(rx.keyframes_received, 1);
    let gap = VideoFrameHeader { sequence:10, keyframe:false, ..hdr };
    assert!(rx.on_frame(&gap).unwrap());
    assert!(rx.frames_dropped > 1);
    rx.on_reset();
    assert_eq!(rx.state, StreamState::AwaitingKeyframe);
}

#[test]
fn stream_receiver_stopped_rejects_frames() {
    let mut rx = VideoStreamReceiver::new();
    rx.on_config(VideoConfig { width:1920, height:1080, fps:60, codec:"h265".into(), bitrate_bps:5_000_000 });
    rx.on_stream_stopped();
    assert_eq!(rx.state, StreamState::Stopped);
    let hdr = VideoFrameHeader { timestamp_micros:0, sequence:1, keyframe:true, width:1920, height:1080, codec:2 };
    assert!(matches!(rx.on_frame(&hdr), Err(StreamError::NotRunning)));
}

#[test]
fn hello_json_roundtrip() {
    let h = Hello {
        protocol_version: PROTOCOL_VERSION,
        app_version: "0.3".into(),
        device_name: "Pixel".into(),
        client_nonce: [1u8; 32],
        pake_message: vec![0x11; 33],
    };
    assert_eq!(parse_json::<Hello>(&json_payload(&h).unwrap()).unwrap(), h);
}

#[test]
fn hello_ack_json_roundtrip() {
    let a = HelloAck {
        protocol_version: PROTOCOL_VERSION,
        host_name: "Mac".into(),
        accepted: true,
        message: "OK".into(),
        host_nonce: [2u8; 32],
        pake_message: vec![0x22; 33],
    };
    assert_eq!(parse_json::<HelloAck>(&json_payload(&a).unwrap()).unwrap(), a);
}

#[test]
fn video_config_json() {
    let vc = VideoConfig { width:1920, height:1080, fps:60, codec:"h265".into(), bitrate_bps:20_000_000 };
    assert_eq!(parse_json::<VideoConfig>(&json_payload(&vc).unwrap()).unwrap(), vc);
}

#[test]
fn input_event_all_variants() {
    let events = vec![
        InputEvent::Pointer { x:0.5, y:0.3, action:PointerAction::Down, pointer_id:0 },
        InputEvent::Pointer { x:0.0, y:1.0, action:PointerAction::Up,   pointer_id:1 },
        InputEvent::Scroll  { delta_x: 0.0, delta_y: -1.5 },
        InputEvent::Key     { key_code: 66, pressed: true  },
        InputEvent::Key     { key_code: 66, pressed: false },
    ];
    for ev in events {
        let round = parse_json::<InputEvent>(&json_payload(&ev).unwrap()).unwrap();
        assert_eq!(round, ev);
    }
}

#[test]
fn multiple_frames_sequence() {
    let mut b = Vec::new();
    for i in 0..5u32 {
        write_frame(&mut b, MessageKind::Ping, &i.to_be_bytes()).unwrap();
    }
    let mut r = b.as_slice();
    for i in 0..5u32 {
        let (k, p) = read_frame(&mut r).unwrap();
        assert_eq!(k, MessageKind::Ping);
        assert_eq!(u32::from_be_bytes(p.try_into().unwrap()), i);
    }
}

#[test]
fn error_message_json() {
    let e = sidescreen_protocol::ProtocolErrorMessage {
        code: "NO_DISPLAY".into(), message: "No display".into(), recoverable: false,
    };
    assert_eq!(parse_json::<sidescreen_protocol::ProtocolErrorMessage>(&json_payload(&e).unwrap()).unwrap(), e);
}
