//! Drives a whole job: list chapters, fetch images, package them (a port of `KeaDownloader.cs`).

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use futures::stream::{self, StreamExt};
use tokio_util::sync::CancellationToken;

use crate::http::Http;
use crate::models::{Chapter, ChapterResult, DownloadOptions, DownloadProgress, DownloadReport, PageImage, SeriesJob};
use crate::sources::{self, Source};
use crate::{naming, netpath, packaging, pdf, Error, SaveFormat};

/// Receives progress updates. Called from download tasks, so it must be cheap.
pub type Progress = Arc<dyn Fn(DownloadProgress) + Send + Sync>;

const TIMEOUT_PREFIX: &str = "The request was canceled due to the configured HttpClient.Timeout";

pub struct Downloader {
    http: Http,
    /// Keep going when a chapter fails rather than abandoning the queue.
    pub continue_on_error: bool,
}

/// Runs a future unless the token fires first.
async fn guard<T>(
    cancel: &CancellationToken,
    f: impl std::future::Future<Output = Result<T, Error>>,
) -> Result<T, Error> {
    tokio::select! {
        biased;
        _ = cancel.cancelled() => Err(Error::Cancelled),
        r = f => r,
    }
}

fn check(cancel: &CancellationToken) -> Result<(), Error> {
    if cancel.is_cancelled() {
        Err(Error::Cancelled)
    } else {
        Ok(())
    }
}

/// Picks a file extension from the bytes, then the content type, then the link.
pub fn image_extension(bytes: &[u8], content_type: Option<&str>, url: &str) -> String {
    let b = bytes;
    if b.len() >= 3 && b[0] == 0xFF && b[1] == 0xD8 && b[2] == 0xFF {
        return ".jpg".into();
    }
    if b.len() >= 8 && b[0] == 0x89 && b[1] == 0x50 && b[2] == 0x4E && b[3] == 0x47 {
        return ".png".into();
    }
    if b.len() >= 6 && b[0] == 0x47 && b[1] == 0x49 && b[2] == 0x46 {
        return ".gif".into();
    }
    if b.len() >= 12 && b[8] == 0x57 && b[9] == 0x45 && b[10] == 0x42 && b[11] == 0x50 {
        return ".webp".into();
    }
    if let Some(ct) = content_type {
        match ct.to_lowercase().as_str() {
            "image/jpeg" | "image/jpg" => return ".jpg".into(),
            "image/png" => return ".png".into(),
            "image/gif" => return ".gif".into(),
            "image/webp" => return ".webp".into(),
            _ => {}
        }
    }
    let path = url::Url::parse(url).map(|u| u.path().to_string()).unwrap_or_default();
    let ext = netpath::extension(&path);
    if ext.is_empty() {
        ".jpg".into()
    } else {
        ext.to_string()
    }
}

struct Resolved {
    job: SeriesJob,
    source: Arc<dyn Source>,
    chapters: Vec<Chapter>,
}

impl Default for Downloader {
    fn default() -> Self {
        Self::new(Http::new())
    }
}

impl Downloader {
    pub fn new(http: Http) -> Self {
        Downloader {
            http,
            continue_on_error: true,
        }
    }

    pub async fn download(
        &self,
        queue: &[SeriesJob],
        options: &DownloadOptions,
        progress: Progress,
        cancel: &CancellationToken,
    ) -> Result<DownloadReport, Error> {
        if options.save_path.trim().is_empty() {
            return Err(Error::msg(
                "Please select a directory for saving. (Parameter 'options')",
            ));
        }
        std::fs::create_dir_all(&options.save_path)?;

        let mut results = Vec::new();
        let mut resolved = Vec::new();
        for job in queue {
            check(cancel)?;
            let Some(source) = sources::by_id(job.series.source) else {
                results.push(ChapterResult {
                    comic: job.name().to_string(),
                    chapter_number: 0,
                    name: "(chapter list)".into(),
                    output_path: None,
                    error: Some(format!("No source called '{}'.", job.series.source)),
                });
                continue;
            };
            let p = progress.clone();
            let listed = guard(cancel, source.chapters(&self.http, &job.series, &move |u| p(u))).await;
            match listed {
                Ok(chapters) => resolved.push(Resolved {
                    job: job.clone(),
                    source,
                    chapters,
                }),
                Err(e) if e.is_cancelled() || !self.continue_on_error => return Err(e),
                Err(e) => results.push(ChapterResult {
                    comic: job.name().to_string(),
                    chapter_number: 0,
                    name: "(chapter list)".into(),
                    output_path: None,
                    error: Some(e.to_string()),
                }),
            }
        }

        let total: usize = resolved
            .iter()
            .map(|r| {
                let (s, e) = r.job.resolve_range(r.chapters.len());
                e - s
            })
            .sum();

        if options.format.is_merged() {
            self.download_merged(&resolved, options, &mut results, &progress, cancel, total)
                .await?;
            progress(DownloadProgress::new("done!", Some(1.0)));
            return Ok(DownloadReport { chapters: results });
        }

        let mut completed = 0usize;
        for r in &resolved {
            check(cancel)?;
            let comic_name = naming::sanitize(Some(r.job.name()), "comic");
            let comic_dir = if options.comic_folders {
                netpath::combine(&options.save_path, &comic_name)
            } else {
                options.save_path.clone()
            };
            std::fs::create_dir_all(&comic_dir)?;

            let (start, end) = r.job.resolve_range(r.chapters.len());
            for i in start..end {
                check(cancel)?;
                let chapter = &r.chapters[i];
                let number = (i + 1) as i32;
                let base = if total == 0 {
                    0.0
                } else {
                    completed as f64 / total as f64
                };
                let span = if total == 0 { 0.0 } else { 1.0 / total as f64 };

                let outcome = self
                    .download_chapter(
                        r,
                        chapter,
                        number,
                        &comic_name,
                        &comic_dir,
                        options,
                        &progress,
                        base,
                        span,
                        cancel,
                    )
                    .await;
                match outcome {
                    Ok(out) => results.push(ChapterResult {
                        comic: r.job.name().to_string(),
                        chapter_number: number,
                        name: chapter.name.clone(),
                        output_path: Some(out),
                        error: None,
                    }),
                    Err(e) if e.is_cancelled() => return Err(e),
                    Err(e) => {
                        results.push(ChapterResult {
                            comic: r.job.name().to_string(),
                            chapter_number: number,
                            name: chapter.name.clone(),
                            output_path: None,
                            error: Some(e.to_string()),
                        });
                        if !self.continue_on_error {
                            return Err(e);
                        }
                    }
                }
                completed += 1;
                progress(DownloadProgress::new(
                    format!("finished chapter {number} of \"{}\"", r.job.name()),
                    if total == 0 {
                        None
                    } else {
                        Some(completed as f64 / total as f64)
                    },
                ));
            }
        }

        progress(DownloadProgress::new("done!", Some(1.0)));
        Ok(DownloadReport { chapters: results })
    }

    #[allow(clippy::too_many_arguments)]
    async fn download_merged(
        &self,
        resolved: &[Resolved],
        options: &DownloadOptions,
        results: &mut Vec<ChapterResult>,
        progress: &Progress,
        cancel: &CancellationToken,
        total: usize,
    ) -> Result<(), Error> {
        let mut completed = 0usize;
        for r in resolved {
            check(cancel)?;
            let comic_name = naming::sanitize(Some(r.job.name()), "comic");
            let comic_dir = if options.comic_folders {
                netpath::combine(&options.save_path, &comic_name)
            } else {
                options.save_path.clone()
            };
            std::fs::create_dir_all(&comic_dir)?;
            let scratch = netpath::combine(&comic_dir, "_merged_scratch");
            std::fs::create_dir_all(&scratch)?;

            let outcome = async {
                let mut all_files: Vec<String> = Vec::new();
                let (start, end) = r.job.resolve_range(r.chapters.len());
                for i in start..end {
                    check(cancel)?;
                    let chapter = &r.chapters[i];
                    let number = (i + 1) as i32;
                    let base = if total == 0 {
                        0.0
                    } else {
                        completed as f64 / total as f64
                    };
                    let span = if total == 0 { 0.0 } else { 1.0 / total as f64 };
                    let chapter_scratch = netpath::combine(&scratch, &format!("{number:05}"));
                    std::fs::create_dir_all(&chapter_scratch)?;

                    let got = async {
                        let images = guard(cancel, r.source.images(&self.http, chapter)).await?;
                        self.download_images(
                            r,
                            &images,
                            chapter,
                            &chapter_scratch,
                            &comic_name,
                            number,
                            options,
                            progress,
                            base,
                            span,
                            cancel,
                        )
                        .await
                    }
                    .await;
                    match got {
                        Ok(files) => {
                            all_files.extend(files);
                            results.push(ChapterResult {
                                comic: r.job.name().to_string(),
                                chapter_number: number,
                                name: chapter.name.clone(),
                                output_path: None,
                                error: None,
                            });
                        }
                        Err(e) if e.is_cancelled() => return Err(e),
                        Err(e) => {
                            results.push(ChapterResult {
                                comic: r.job.name().to_string(),
                                chapter_number: number,
                                name: chapter.name.clone(),
                                output_path: None,
                                error: Some(e.to_string()),
                            });
                            if !self.continue_on_error {
                                return Err(e);
                            }
                        }
                    }
                    completed += 1;
                    progress(DownloadProgress::new(
                        format!("downloaded chapter {number} of \"{}\"", r.job.name()),
                        if total == 0 {
                            None
                        } else {
                            Some(completed as f64 / total as f64)
                        },
                    ));
                }
                if all_files.is_empty() {
                    return Ok(());
                }
                let label = naming::sanitize(Some(r.job.name()), "comic");
                let ext = if options.format == SaveFormat::MergedCbz {
                    ".cbz"
                } else {
                    ".pdf"
                };
                let output = naming::ensure_unique(&netpath::combine(&comic_dir, &format!("{label}{ext}")))?;
                progress(DownloadProgress::new(
                    format!("writing {}", netpath::file_name(&output)),
                    Some(completed as f64 / total.max(1) as f64),
                ));
                let (files, out) = (all_files, output.clone());
                let merged_cbz = options.format == SaveFormat::MergedCbz;
                tokio::task::spawn_blocking(move || {
                    if merged_cbz {
                        packaging::write_cbz(&files, &out)
                    } else {
                        pdf::write_files(&files, &out)
                    }
                })
                .await
                .map_err(|e| Error::msg(e.to_string()))??;
                for res in results.iter_mut() {
                    if res.comic == r.job.name() && res.error.is_none() {
                        res.output_path = Some(output.clone());
                    }
                }
                Ok(())
            }
            .await;
            if std::path::Path::new(&scratch).is_dir() {
                let _ = std::fs::remove_dir_all(&scratch);
            }
            outcome?;
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    async fn download_chapter(
        &self,
        r: &Resolved,
        chapter: &Chapter,
        number: i32,
        comic_name: &str,
        comic_dir: &str,
        options: &DownloadOptions,
        progress: &Progress,
        base: f64,
        span: f64,
        cancel: &CancellationToken,
    ) -> Result<String, Error> {
        progress(DownloadProgress::new(
            format!("grabbing the html of chapter {number} of \"{}\"", r.job.name()),
            Some(base),
        ));
        let images = guard(cancel, r.source.images(&self.http, chapter)).await?;
        let label = naming::chapter_label(number, Some(&chapter.name));

        let uses_own_folder = options.chapter_folders || options.format != SaveFormat::MultipleImages;
        let is_scratch = options.format != SaveFormat::MultipleImages;
        let image_dir = if uses_own_folder {
            netpath::combine(comic_dir, &label)
        } else {
            comic_dir.to_string()
        };
        std::fs::create_dir_all(&image_dir)?;

        let result = async {
            let files = self
                .download_images(
                    r, &images, chapter, &image_dir, comic_name, number, options, progress, base, span, cancel,
                )
                .await?;
            let (ext, verb) = match options.format {
                SaveFormat::MultipleImages => return Ok(image_dir.clone()),
                SaveFormat::Pdf => (".pdf", "writing"),
                SaveFormat::Cbz => (".cbz", "writing"),
                SaveFormat::OneImage => (".png", "stitching"),
                _ => return Err(Error::msg("Unknown save format.")),
            };
            let output = naming::ensure_unique(&netpath::combine(comic_dir, &format!("{label}{ext}")))?;
            progress(DownloadProgress::new(
                format!("{verb} {}", netpath::file_name(&output)),
                Some(base),
            ));
            let (format, out, max_h) = (options.format, output.clone(), options.max_stitched_height);
            tokio::task::spawn_blocking(move || match format {
                SaveFormat::Pdf => pdf::write_files(&files, &out),
                SaveFormat::Cbz => packaging::write_cbz(&files, &out),
                _ => packaging::write_stitched_image(&files, &out, max_h),
            })
            .await
            .map_err(|e| Error::msg(e.to_string()))??;
            Ok(output)
        }
        .await;

        if is_scratch
            && uses_own_folder
            && !paths_equal(&image_dir, comic_dir)
            && std::path::Path::new(&image_dir).is_dir()
        {
            let _ = std::fs::remove_dir_all(&image_dir);
        }
        result
    }

    async fn image_with_retry(
        &self,
        source: &dyn Source,
        chapter: &Chapter,
        image: &PageImage,
        cancel: &CancellationToken,
    ) -> Result<(Vec<u8>, Option<String>), Error> {
        const ATTEMPTS: u64 = 4;
        let headers = source.image_headers(chapter, image);
        let mut attempt = 1;
        loop {
            match guard(cancel, self.http.get_bytes(&image.url, &headers)).await {
                Ok(v) => return Ok(v),
                Err(e) if e.is_cancelled() => return Err(e),
                Err(_) if attempt < ATTEMPTS => {
                    tokio::select! {
                        _ = cancel.cancelled() => return Err(Error::Cancelled),
                        _ = tokio::time::sleep(Duration::from_secs(2 * attempt)) => {}
                    }
                    attempt += 1;
                }
                Err(e) if e.to_string().starts_with(TIMEOUT_PREFIX) => {
                    return Err(Error::msg("Timed out fetching an image after several tries."))
                }
                Err(e) => return Err(e),
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn download_images(
        &self,
        r: &Resolved,
        images: &[PageImage],
        chapter: &Chapter,
        image_dir: &str,
        comic_name: &str,
        number: i32,
        options: &DownloadOptions,
        progress: &Progress,
        base: f64,
        span: f64,
        cancel: &CancellationToken,
    ) -> Result<Vec<String>, Error> {
        let count = images.len();
        let done = AtomicUsize::new(0);
        let concurrency = options.max_parallel_downloads.clamp(1, 16);
        let display = r.job.name();

        let outcomes: Vec<(usize, Result<String, Error>)> = stream::iter(0..count)
            .map(
                |index| -> futures::future::BoxFuture<'_, (usize, Result<String, Error>)> {
                    let done = &done;
                    let image = &images[index];
                    Box::pin(async move {
                        let res = async {
                            let (bytes, content_type) =
                                self.image_with_retry(r.source.as_ref(), chapter, image, cancel).await?;
                            let bytes = r.source.finish_image(image, bytes)?;
                            let ext = image_extension(&bytes, content_type.as_deref(), &image.url);
                            let path =
                                netpath::combine(image_dir, &naming::image_file_name(comic_name, number, index, &ext));
                            guard(cancel, async {
                                tokio::fs::write(&path, &bytes).await.map_err(Error::from)
                            })
                            .await?;
                            let d = done.fetch_add(1, Ordering::SeqCst) + 1;
                            progress(DownloadProgress::new(
                                format!("downloading image {d} of {count} of chapter {number} of \"{display}\""),
                                Some(base + span * d as f64 / count as f64),
                            ));
                            Ok(path)
                        }
                        .await;
                        (index, res)
                    })
                },
            )
            .buffer_unordered(concurrency)
            .collect()
            .await;

        check(cancel)?;
        let mut files = vec![String::new(); count];
        let mut failures = Vec::new();
        for (index, res) in outcomes {
            match res {
                Ok(p) => files[index] = p,
                Err(e) if e.is_cancelled() => return Err(e),
                Err(e) => failures.push(e.to_string()),
            }
        }
        if !failures.is_empty() {
            let inner: String = failures.iter().map(|f| format!(" ({f})")).collect();
            return Err(Error::msg(format!(
                "{} of {count} images failed in chapter {number}.{inner}",
                failures.len()
            )));
        }
        Ok(files)
    }
}

fn paths_equal(a: &str, b: &str) -> bool {
    let a = netpath::full_path(a);
    let b = netpath::full_path(b);
    netpath::path_eq(netpath::trim_end_separator(&a), netpath::trim_end_separator(&b))
}

#[cfg(test)]
mod send_check {
    use super::*;

    fn is_send<T: Send>(_: T) {}

    #[allow(dead_code)]
    fn download_is_send(d: &Downloader, q: &[SeriesJob], o: &DownloadOptions, p: Progress, c: &CancellationToken) {
        is_send(d.download(q, o, p, c));
    }
}
