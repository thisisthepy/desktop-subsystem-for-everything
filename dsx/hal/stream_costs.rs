//! What a guest stream of the renderer waits for: which of its calls the guest has to have an answer of
//! before it goes on, how often it asks each, and where the time goes meanwhile.
//!
//! An app asks the graphics driver hundreds of things before it draws anything, and each question that
//! has an answer is a way to the renderer and back. The renderer sees all of it in the stream it reads and
//! answers: from the guest's bytes that end in a question to the answer is the renderer's own time, and from
//! an answer to the next bytes is the guest's and that of both ways. [`StreamCosts`] is told of each read and
//! write, and says at a few moments what came until then: once a device was made, after one, two, four
//! seconds and so on while the guest asks, and when the stream ends. A line also has how many command pools and
//! buffers the guest keeps, which a driver holds memory for.
//!
//! It is for measuring: a platform makes one only when [`WANTED`] is set in the renderer's environment, and a
//! stream has none otherwise.

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

/// The variable of the environment that has the streams counted.
pub const WANTED: &str = "DSX_GFX_STREAM_COSTS";

/// How many calls a line names, those that took the longest first.
const NAMED: usize = 14;
/// When the first line is said whatever the guest asks. Each next one is after twice the time.
const FIRST: Duration = Duration::from_secs(1);
/// `vkCreateDevice`.
const CREATE_DEVICE: u32 = 20011;
/// `vkCreateCommandPool` and `vkDestroyCommandPool`.
const POOLS: [u32; 2] = [20085, 20086];
/// `vkAllocateCommandBuffers` and `vkFreeCommandBuffers`. ANGLE and Skia take and free one with each.
const BUFFERS: [u32; 2] = [20088, 20089];

/// The calls by the numbers that the stream has for them.
const CALLS: &[(u32, &str)] = &[
    (20000, "CreateInstance"),
    (20002, "EnumeratePhysicalDevices"),
    (20003, "GetPhysicalDeviceFeatures"),
    (20004, "GetPhysicalDeviceFormatProperties"),
    (20005, "GetPhysicalDeviceImageFormatProperties"),
    (20006, "GetPhysicalDeviceProperties"),
    (20007, "GetPhysicalDeviceQueueFamilyProperties"),
    (20008, "GetPhysicalDeviceMemoryProperties"),
    (20009, "GetInstanceProcAddr"),
    (20011, "CreateDevice"),
    (20013, "EnumerateInstanceExtensionProperties"),
    (20014, "EnumerateDeviceExtensionProperties"),
    (20015, "EnumerateInstanceLayerProperties"),
    (20016, "EnumerateDeviceLayerProperties"),
    (20017, "GetDeviceQueue"),
    (20018, "QueueSubmit"),
    (20019, "QueueWaitIdle"),
    (20020, "DeviceWaitIdle"),
    (20021, "AllocateMemory"),
    (20023, "MapMemory"),
    (20030, "GetBufferMemoryRequirements"),
    (20031, "GetImageMemoryRequirements"),
    (20033, "GetPhysicalDeviceSparseImageFormatProperties"),
    (20035, "CreateFence"),
    (20038, "GetFenceStatus"),
    (20039, "WaitForFences"),
    (20040, "CreateSemaphore"),
    (20050, "CreateBuffer"),
    (20054, "CreateImage"),
    (20059, "CreateShaderModule"),
    (20061, "CreatePipelineCache"),
    (20063, "GetPipelineCacheData"),
    (20065, "CreateGraphicsPipelines"),
    (20066, "CreateComputePipelines"),
    (20072, "CreateDescriptorSetLayout"),
    (20074, "CreateDescriptorPool"),
    (20082, "CreateRenderPass"),
    (20085, "CreateCommandPool"),
    (20088, "AllocateCommandBuffers"),
    (20137, "EnumerateInstanceVersion"),
    (20143, "EnumeratePhysicalDeviceGroups"),
    (20144, "GetImageMemoryRequirements2"),
    (20145, "GetBufferMemoryRequirements2"),
    (20147, "GetPhysicalDeviceFeatures2"),
    (20148, "GetPhysicalDeviceProperties2"),
    (20149, "GetPhysicalDeviceFormatProperties2"),
    (20150, "GetPhysicalDeviceImageFormatProperties2"),
    (20151, "GetPhysicalDeviceQueueFamilyProperties2"),
    (20152, "GetPhysicalDeviceMemoryProperties2"),
    (20153, "GetPhysicalDeviceSparseImageFormatProperties2"),
    (20155, "GetDeviceQueue2"),
    (20156, "CreateSamplerYcbcrConversion"),
    (20161, "GetPhysicalDeviceExternalBufferProperties"),
    (20162, "GetPhysicalDeviceExternalFenceProperties"),
    (20163, "GetPhysicalDeviceExternalSemaphoreProperties"),
    (20177, "GetPhysicalDevicePresentRectanglesKHR"),
    (20198, "GetPhysicalDeviceFeatures2KHR"),
    (20199, "GetPhysicalDeviceProperties2KHR"),
    (20200, "GetPhysicalDeviceFormatProperties2KHR"),
    (20201, "GetPhysicalDeviceImageFormatProperties2KHR"),
    (20202, "GetPhysicalDeviceQueueFamilyProperties2KHR"),
    (20203, "GetPhysicalDeviceMemoryProperties2KHR"),
    (20204, "GetPhysicalDeviceSparseImageFormatProperties2KHR"),
    (20210, "GetPhysicalDeviceExternalBufferPropertiesKHR"),
    (20215, "GetPhysicalDeviceExternalSemaphorePropertiesKHR"),
    (20219, "GetSemaphoreFdKHR"),
    (20230, "GetPhysicalDeviceExternalFencePropertiesKHR"),
    (20251, "GetSwapchainGrallocUsageANDROID"),
    (20253, "QueueSignalReleaseImageANDROID"),
    (20317, "MapMemoryIntoAddressSpaceGOOGLE"),
    (20325, "CreateImageWithRequirementsGOOGLE"),
    (20326, "CreateBufferWithRequirementsGOOGLE"),
    (20327, "GetMemoryHostAddressInfoGOOGLE"),
    (20330, "QueueSubmitAsyncGOOGLE"),
    (20333, "GetLinearImageLayoutGOOGLE"),
    (20340, "QueueFlushCommandsGOOGLE"),
    (224777382, "WaitSemaphores"),
    (243985229, "QueueSignalReleaseImageANDROIDAsyncGOOGLE"),
    (267932433, "QueueCommitDescriptorSetUpdatesGOOGLE"),
    (279590827, "CreateRenderPass2"),
    (282247593, "GetPhysicalDeviceToolPropertiesEXT"),
    (282325414, "GetLinearImageLayout2GOOGLE"),
    (286895278, "GetPhysicalDeviceToolProperties"),
    (292092830, "QueueSubmitAsync2GOOGLE"),
];

/// What one kind of question took.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct Asked {
    count: u32,
    /// From the last bytes of the question to the answer.
    renderer: Duration,
    /// From the answer before it to its last bytes: the guest until it asked, and both ways.
    guest: Duration,
    answers: u64,
}

/// What came in one stream so far.
pub struct StreamCosts {
    began: Instant,
    /// The first four bytes of a stream are no call.
    skip: u64,
    /// The head of a call that came in part.
    head: Vec<u8>,
    calls: u64,
    bytes: u64,
    last: u32,
    /// How often each of [`POOLS`] and [`BUFFERS`] came, in their order.
    kept: [u32; 4],
    asked: BTreeMap<u32, Asked>,
    /// When the bytes came that are not answered yet.
    came: Option<Instant>,
    /// When the last answer went, and the first bytes after it had not come.
    answered: Instant,
    waited: Duration,
    /// How long after the start the next line is said.
    says: Duration,
    broken: bool,
}

impl StreamCosts {
    /// One when the environment asks for it.
    pub fn wanted() -> Option<Self> {
        std::env::var_os(WANTED).map(|_| Self::new(Instant::now()))
    }

    pub fn new(now: Instant) -> Self {
        Self {
            began: now,
            skip: 4,
            head: Vec::new(),
            calls: 0,
            bytes: 0,
            last: 0,
            kept: [0; 4],
            asked: BTreeMap::new(),
            came: None,
            answered: now,
            waited: Duration::ZERO,
            says: FIRST,
            broken: false,
        }
    }

    /// `bytes` came from the guest at `now`.
    pub fn read(&mut self, bytes: &[u8], now: Instant) {
        self.bytes += bytes.len() as u64;
        self.waited = now.saturating_duration_since(self.answered);
        self.came = Some(now);
        self.follow(bytes);
    }

    /// Follows the calls: each begins with its number and its length, of four bytes each.
    fn follow(&mut self, mut bytes: &[u8]) {
        while !bytes.is_empty() && !self.broken {
            let over = self.skip.min(bytes.len() as u64) as usize;
            self.skip -= over as u64;
            bytes = &bytes[over..];
            let wants = (8 - self.head.len()).min(bytes.len());
            self.head.extend_from_slice(&bytes[..wants]);
            bytes = &bytes[wants..];
            if self.head.len() == 8 {
                let word = |at: usize| {
                    u32::from_le_bytes(self.head[at..at + 4].try_into().expect("four bytes"))
                };
                let (call, len) = (word(0), word(4));
                self.head.clear();
                // It is not what this knows how to follow.
                self.broken = len < 8;
                self.last = call;
                self.calls += 1;
                let kept = [POOLS, BUFFERS].concat();
                if let Some(at) = kept.iter().position(|&one| one == call) {
                    self.kept[at] += 1;
                }
                self.skip = u64::from(len).saturating_sub(8);
            }
        }
    }

    /// The renderer answered with `len` bytes at `now`. A line to be said, if this is a moment for one.
    pub fn wrote(&mut self, len: usize, now: Instant) -> Option<String> {
        let asked = self.asked.entry(self.last).or_default();
        asked.answers += len as u64;
        if let Some(came) = self.came.take() {
            asked.count += 1;
            asked.renderer += now.saturating_duration_since(came);
            asked.guest += self.waited;
        }
        self.answered = now;
        let since = now.saturating_duration_since(self.began);
        let late = since >= self.says;
        while since >= self.says {
            self.says *= 2;
        }
        if self.last == CREATE_DEVICE {
            Some(self.line("a device was made", now))
        } else {
            late.then(|| self.line("time passed", now))
        }
    }

    /// The line for the stream's end. `None` when the guest never waited.
    pub fn ended(&self, now: Instant) -> Option<String> {
        (!self.asked.is_empty()).then(|| self.line("the stream ended", now))
    }

    fn line(&self, when: &str, now: Instant) -> String {
        let ms = |time: Duration| time.as_secs_f64() * 1e3;
        let mut all: Vec<_> = self.asked.iter().collect();
        all.sort_by_key(|(_, asked)| std::cmp::Reverse(asked.renderer + asked.guest));
        let sum = |of: fn(&Asked) -> Duration| -> Duration { self.asked.values().map(of).sum() };
        let count: u32 = self.asked.values().map(|asked| asked.count).sum();
        let named: Vec<String> = (all.iter().take(NAMED))
            .map(|(call, asked)| {
                format!(
                    "{} {} times, renderer {:.1}, guest and ways {:.1}",
                    name(**call),
                    asked.count,
                    ms(asked.renderer),
                    ms(asked.guest)
                )
            })
            .collect();
        format!(
            "stream costs, {when} after {:.0} ms: {count} questions of {} calls in {} KiB, in ms: renderer \
             {:.1}, guest and ways {:.1}{}; {} command pools made and {} \
             gone, {} buffers and {}; {}",
            ms(now.saturating_duration_since(self.began)),
            self.calls,
            self.bytes >> 10,
            ms(sum(|asked| asked.renderer)),
            ms(sum(|asked| asked.guest)),
            if self.broken { " (not followed to here)" } else { "" },
            self.kept[0],
            self.kept[1],
            self.kept[2],
            self.kept[3],
            named.join("; ")
        )
    }
}

fn name(call: u32) -> String {
    match CALLS.binary_search_by_key(&call, |&(number, _)| number) {
        Ok(at) => CALLS[at].1.to_string(),
        Err(_) => format!("call {call}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn call(number: u32, body: usize) -> Vec<u8> {
        let mut bytes = number.to_le_bytes().to_vec();
        bytes.extend((8 + body as u32).to_le_bytes());
        bytes.extend(vec![0xFF; body]);
        bytes
    }

    #[test]
    fn nfr4_each_question_is_counted_with_the_time_of_both_sides() {
        let at = |ms: u64| Duration::from_millis(ms);
        let start = Instant::now();
        let mut costs = StreamCosts::new(start);
        // The stream's first word, two calls that nobody waits for and one that is a question, in pieces.
        let mut bytes = vec![0; 4];
        bytes.extend(call(20018, 100));
        bytes.extend(call(20065, 3));
        bytes.extend(call(20004, 12));
        for piece in bytes.chunks(7) {
            costs.read(piece, start + at(5));
        }
        assert_eq!(costs.wrote(12, start + at(7)), None);
        for round in 0..3 {
            let from = start + at(10 * (round + 1));
            costs.read(&call(20004, 12), from);
            assert_eq!(costs.wrote(12, from + at(1)), None);
        }
        let format = costs.asked[&20004];
        assert_eq!((format.count, format.answers), (4, 48));
        assert_eq!(format.renderer, at(2 + 3));
        assert_eq!(format.guest, at(5 + 3 + 9 + 9));
        assert_eq!((costs.calls, costs.broken), (6, false));

        costs.read(&call(CREATE_DEVICE, 40), start + at(50));
        let line = costs.wrote(16, start + at(90)).expect("a device was made");
        assert!(line.contains("a device was made after 90 ms: 5 questions of 7 calls"));
        assert!(
            line.contains("CreateDevice 1 times, renderer 40.0"),
            "{line}"
        );
        costs.read(&call(1, 0), start + at(1100));
        let line = costs.wrote(4, start + at(1101)).expect("a second went by");
        assert!(line.contains("call 1 1 times"), "{line}");
        costs.read(&call(1, 0), start + at(1200));
        assert_eq!(costs.wrote(4, start + at(1201)), None, "said once");
        let mut kept = call(POOLS[0], 30);
        (0..3).for_each(|_| kept.extend(call(BUFFERS[0], 30)));
        kept.extend(call(BUFFERS[1], 30));
        costs.read(&kept, start + at(2000));
        let line = costs
            .wrote(4, start + at(2001))
            .expect("two seconds went by");
        assert!(
            line.contains("1 command pools made and 0 gone, 3 buffers and 1;"),
            "{line}"
        );
        assert!(costs.ended(start + at(1300)).is_some());
        assert!(StreamCosts::new(start).ended(start).is_none());
    }

    #[test]
    fn nfr4_the_calls_are_in_order_for_their_names_to_be_found() {
        assert!(CALLS.windows(2).all(|two| two[0].0 < two[1].0));
        assert_eq!(name(20004), "GetPhysicalDeviceFormatProperties");
    }
}
