use super::*;

const PACKAGED: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<MPD xmlns="urn:mpeg:dash:schema:mpd:2011" minBufferTime="PT2S" type="static"
     mediaPresentationDuration="PT96S">
  <Period id="0">
    <AdaptationSet id="0" contentType="audio" segmentAlignment="true">
      <SegmentTemplate timescale="48000" startNumber="3"/>
      <Representation id="1" bandwidth="160000" codecs="Opus" mimeType="audio/mp4"
                      audioSamplingRate="48000">
        <SegmentTemplate initialization="init-160.mp4" media="seg-160-$Number$.m4s">
          <SegmentTimeline><S t="0" d="192648"/><S d="192000" r="21"/></SegmentTimeline>
        </SegmentTemplate>
      </Representation>
    </AdaptationSet>
  </Period>
</MPD>"#;

#[test]
fn a_representation_inherits_from_its_parents() {
    let manifest = parse(PACKAGED).unwrap();
    assert_eq!((manifest.duration, manifest.min_buffer_time), (Some(96.0), 2.0));
    let period = &manifest.periods[0];
    assert_eq!((period.start, period.end), (0.0, Some(96.0)));
    let audio = &period.adaptation_sets[0].representations[0];
    assert_eq!(audio.content_type, ContentType::Audio);
    assert_eq!((audio.bandwidth, audio.sample_rate), (160_000, Some(48_000)));
    let Segments::Template { base, media, start_number, timing } = &audio.segments else {
        panic!("not a template");
    };
    assert_eq!((base.timescale, *start_number), (48_000, 3));
    assert_eq!(base.initialization.as_ref().unwrap().url.as_deref(), Some("init-160.mp4"));
    assert_eq!(media, "seg-160-$Number$.m4s");
    let Timing::Timeline(runs) = timing else { panic!("no timeline") };
    assert_eq!(runs[1], Run { start: None, duration: 192_000, repeat: 21 });
}

#[test]
fn periods_follow_each_other() {
    let manifest = parse(
        r#"<MPD mediaPresentationDuration="PT1M"><Period duration="PT10S"/><Period/>
           <Period start="PT30S"/></MPD>"#,
    )
    .unwrap();
    let spans: Vec<_> = manifest.periods.iter().map(|period| (period.start, period.end)).collect();
    assert_eq!(spans, [(0.0, Some(10.0)), (10.0, Some(30.0)), (30.0, Some(60.0))]);
}

#[test]
fn templates_fill_in() {
    let fill = |pattern| fill_template(pattern, "a1", 64_000, 7, 1234);
    assert_eq!(fill("$RepresentationID$/$Number%05d$.m4s"), "a1/00007.m4s");
    assert_eq!(fill("t$Time$-$Bandwidth$$$"), "t1234-64000$");
}

#[test]
fn durations_read_in_seconds() {
    assert_eq!(parse_duration("PT1H2M3.5S"), Some(3723.5));
    assert_eq!(parse_duration("P1DT1S"), Some(86_401.0));
    assert_eq!(parse_duration("1S"), None);
    assert_eq!(parse_duration("PT5"), None);
}

#[test]
fn nonsense_is_refused() {
    assert!(parse("<html/>").is_err());
    assert!(parse("not xml").is_err());
    assert!(parse(&PACKAGED.replace("\"48000\" start", "\"0\" start")).is_err());
}
