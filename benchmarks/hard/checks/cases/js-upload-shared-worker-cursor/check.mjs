import { ChunkUploader } from "./src/chunkUploader.js";
import { uploadChunks } from "./src/chunkedUpload.js";

function check(condition, message) {
  if (!condition) {
    console.log(`CHECK_FAIL: ${message}`);
    process.exit(1);
  }
}

class MemoryUploader extends ChunkUploader {
  constructor(delayMs) {
    super();
    this.delayMs = delayMs;
    this.stored = new Map();
    this.inFlight = 0;
    this.peak = 0;
    this.duplicates = 0;
  }

  async put(index, body) {
    this.inFlight += 1;
    this.peak = Math.max(this.peak, this.inFlight);
    try {
      await new Promise((resolve) => setTimeout(resolve, this.delayMs));
      if (this.stored.has(index)) {
        this.duplicates += 1;
        throw new Error(`duplicate chunk ${index}`);
      }
      this.stored.set(index, body);
    } finally {
      this.inFlight -= 1;
    }
  }

  async complete(partCount) {
    if (this.stored.size !== partCount) {
      throw new Error(`expected ${partCount} chunks, stored ${this.stored.size}`);
    }
    for (let index = 0; index < partCount; index += 1) {
      if (!this.stored.has(index)) {
        throw new Error(`missing chunk ${index}`);
      }
    }
    return this.stored.size;
  }
}

const parts = Array.from({ length: 7 }, (_, index) => `part-${index}`);
const uploader = new MemoryUploader(5);
let completed;
try {
  completed = await uploadChunks(uploader, parts, 3);
} catch (error) {
  check(false, `parallel upload failed: ${error.message}`);
}

check(completed === parts.length, `expected ${parts.length} completed chunks, got ${completed}`);
check(uploader.duplicates === 0, `uploader saw ${uploader.duplicates} duplicate puts`);
check(uploader.stored.size === parts.length, `stored ${uploader.stored.size} unique chunks`);
for (let index = 0; index < parts.length; index += 1) {
  check(uploader.stored.get(index) === parts[index], `chunk ${index} has the wrong body`);
}
check(uploader.peak <= 3, `more than 3 puts in flight: ${uploader.peak}`);
check(uploader.peak >= 2, `upload did not run concurrently: peak was ${uploader.peak}`);

console.log("CHECK_OK");
